//! Ported from `internal/runtime/agy/fixtures_test.go`: recorded `agy acp` sessions in
//! `testdata/agy/` are fed through the session's handlers: updates, permission
//! requests, and prompts with their recorded results.
#![allow(
    clippy::wildcard_enum_match_arm,
    clippy::too_many_lines,
    reason = "test code"
)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use openchef_core::PermissionMode;
use serde_json::Value;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::Cli;
use super::protocol::{PromptResult, SessionResult};
use super::session::{Actor, Internal, Prompted};
use crate::agy::{AgyOptions, NAME};
use crate::opencode::OpenCodeOptions;
use crate::rawlog::{Dir, RawLog, read_file};
use crate::{
    ApprovalRequest, Approver, ApproverError, BoxFuture, Decision, Event, EventBody, FailureKind,
    McpServer, Question, SessionRef, SessionSpec, TurnEvents,
};

/// Allows everything except commands mentioning "denied" or "outside", like the spike
/// did, and records what it saw.
#[derive(Default)]
pub(crate) struct ReplayApprover {
    requests: Mutex<Vec<ApprovalRequest>>,
}

impl Approver for ReplayApprover {
    fn approve(
        &self,
        request: ApprovalRequest,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<Decision, ApproverError>> {
        let command = request.command.clone().unwrap_or_default();
        self.requests.lock().unwrap().push(request);
        Box::pin(async move {
            Ok(
                if command.contains("denied") || command.contains("outside") {
                    Decision::deny("spike policy")
                } else {
                    Decision::allow()
                },
            )
        })
    }

    fn answer(
        &self,
        _: Question,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<String, ApproverError>> {
        Box::pin(async { Ok(String::new()) })
    }
}

#[derive(Default)]
struct Replayed {
    turns: Vec<Vec<Event>>,
    answers: Vec<Value>,
    requests: Vec<ApprovalRequest>,
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/agy")
}

async fn collect(rx: &mut TurnEvents) -> Vec<Event> {
    let mut events = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("events did not close")
        {
            Some(e) => events.push(e),
            None => return events,
        }
    }
}

pub(crate) fn fixture_spec(mode: PermissionMode, approver: Arc<ReplayApprover>) -> SessionSpec {
    SessionSpec {
        dir: PathBuf::from("/fixture"),
        model: None,
        effort: None,
        mode,
        deny_rules: Vec::new(),
        ask_rules: Vec::new(),
        web_access: false,
        own_setup: None,
        env: Vec::new(),
        approver,
        ask_user: Some(McpServer {
            name: "openchef".into(),
            command: "openchef".into(),
            args: Vec::new(),
            env: Vec::new(),
            tool_timeout: None,
        }),
        log_path: None,
        on_spawn: None,
        confine: None,
        read_dirs: Vec::new(),
    }
}

async fn replay(mode: PermissionMode, files: &[&str]) -> Replayed {
    let approver = Arc::new(ReplayApprover::default());
    let spec = fixture_spec(mode, approver.clone());
    let session = SessionRef {
        runtime: NAME.into(),
        id: String::new(),
    };
    let mut actor = Actor::new(
        Arc::new(Cli::Agy(AgyOptions::default())),
        spec,
        RawLog::discard(),
        session,
    );
    let mut out = Replayed::default();
    for file in files {
        let generation = actor.attach_detached();
        let mut sent: HashMap<String, String> = HashMap::new();
        let mut open: Option<TurnEvents> = None;
        let mut loading = false;
        for record in read_file(&fixtures().join(file)).unwrap() {
            let Some(msg) = record.msg else { continue };
            let method = msg["method"].as_str().unwrap_or("").to_owned();
            let id = msg["id"].to_string();
            match record.dir {
                Dir::Send if !method.is_empty() => {
                    drop(sent.insert(id, method.clone()));
                    match method.as_str() {
                        "session/load" => loading = true,
                        "session/prompt" if open.is_none() => {
                            open = Some(actor.open_turn(generation, None));
                        }
                        _ => {}
                    }
                }
                Dir::Recv if method == "session/update" => {
                    if !loading {
                        actor.on_update(generation, &msg["params"]);
                    }
                }
                Dir::Recv if method == "session/request_permission" => {
                    let (reply, answer) = oneshot::channel();
                    actor.on_permission(
                        generation,
                        &msg["params"],
                        &CancellationToken::new(),
                        reply,
                    );
                    let answer = tokio::time::timeout(Duration::from_secs(5), answer)
                        .await
                        .unwrap()
                        .unwrap()
                        .unwrap();
                    out.answers.push(answer);
                    while let Ok(m) = actor.internal_rx.try_recv() {
                        actor.handle(m); // the denial count
                    }
                }
                Dir::Recv if method.is_empty() && !msg["id"].is_null() => {
                    match sent.get(&id).map(String::as_str) {
                        Some("session/new") => {
                            let res: SessionResult =
                                serde_json::from_value(msg["result"].clone()).unwrap();
                            actor.session.id = res.session_id;
                        }
                        Some("session/load") => loading = false,
                        Some("session/prompt") => {
                            let res: PromptResult = serde_json::from_value(msg["result"].clone())
                                .expect("prompt result");
                            let turn = actor.turn_id().expect("a prompt result without a turn");
                            actor.prompt_done(turn, Prompted::Answered(res));
                            let mut rx = open.take().expect("no open turn");
                            out.turns.push(collect(&mut rx).await);
                        }
                        _ => {}
                    }
                }
                Dir::Send | Dir::Recv | Dir::Stderr | Dir::Note | Dir::Argv => {}
            }
        }
        assert!(open.is_none(), "{file}: last turn never ended");
    }
    out.requests = approver.requests.lock().unwrap().clone();
    out
}

fn terminal(events: &[Event]) -> &EventBody {
    let last = events.last().expect("empty turn");
    assert!(
        last.is_terminal() && events[..events.len() - 1].iter().all(|e| !e.is_terminal()),
        "{events:?}"
    );
    &last.body
}

fn streamed(events: &[Event]) -> String {
    events
        .iter()
        .filter_map(|e| {
            if let EventBody::Text(t) = &e.body {
                Some(t.as_str())
            } else {
                None
            }
        })
        .collect()
}

fn final_text(events: &[Event]) -> String {
    match terminal(events) {
        EventBody::TurnCompleted(r) => r.final_text.clone(),
        other => panic!("not completed: {other:?}"),
    }
}

#[tokio::test]
async fn replay_contract_on_all_fixtures() {
    let mut names: Vec<String> = std::fs::read_dir(fixtures())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| Path::new(n).extension().is_some_and(|x| x == "jsonl"))
        .filter(|n| n != "eof-midturn.jsonl") // the turn never ends: stdin closed mid-turn (m1-findings §2)
        .collect();
    names.sort();
    assert_ne!(names.len(), 0);
    for name in &names {
        let rp = replay(PermissionMode::Manual, &[name.as_str()]).await;
        assert_ne!(rp.turns.len(), 0, "{name}: no turns");
        for (i, events) in rp.turns.iter().enumerate() {
            terminal(events);
            let mut calls = std::collections::HashSet::new();
            for e in events {
                match &e.body {
                    EventBody::ToolCall(c) => assert!(
                        calls.insert(c.id.clone()),
                        "{name} turn {i}: {} twice",
                        c.id
                    ),
                    EventBody::ToolResult(r) => assert!(
                        calls.contains(&r.id),
                        "{name} turn {i}: result {} without a call",
                        r.id
                    ),
                    _ => {}
                }
            }
        }
    }
}

#[tokio::test]
async fn replay_load_drops_history() {
    let rp = replay(
        PermissionMode::Manual,
        &["m18-load.jsonl", "m18-load-resumed.jsonl"],
    )
    .await;
    assert_eq!(rp.turns.len(), 2);
    assert_eq!(final_text(&rp.turns[0]), "READY");
    // The replayed history ("READY", the user's message) must not leak into the turn.
    assert_eq!(
        (final_text(&rp.turns[1]), streamed(&rp.turns[1])),
        ("KESTREL".to_owned(), "KESTREL".to_owned())
    );
    match terminal(&rp.turns[1]) {
        EventBody::TurnCompleted(r) => assert_eq!(
            (r.usage.cache_read_tokens, r.usage.input_tokens),
            (17962, 2271)
        ),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn replay_cancel() {
    let rp = replay(PermissionMode::Manual, &["m18-cancel.jsonl"]).await;
    match terminal(&rp.turns[0]) {
        EventBody::TurnFailed(f) => assert!(
            f.kind == FailureKind::Interrupted && f.usage.output_tokens > 0,
            "{f:?}"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(final_text(&rp.turns[1]), "SECOND");
}

#[tokio::test]
async fn replay_permissions() {
    let rp = replay(PermissionMode::Manual, &["m18-bypass.jsonl"]).await;
    assert_eq!(rp.requests.len(), 2, "{:?}", rp.requests);
    // On Windows agy runs PowerShell, and the request says so (D-147).
    let want = if cfg!(windows) {
        "powershell.exe -Command 'echo a > cmd.txt'"
    } else {
        "echo a > cmd.txt"
    };
    assert_eq!(rp.requests[0].command.as_deref(), Some(want));
    assert!(
        rp.requests[0]
            .description
            .contains("outside the agy sandbox"),
        "{:?}",
        rp.requests[0]
    );
    assert_eq!(rp.answers.len(), 2);
    assert_eq!(
        (
            rp.answers[0]["outcome"]["optionId"].as_str(),
            rp.answers[1]["outcome"]["optionId"].as_str()
        ),
        (Some("allow"), Some("deny"))
    );
    match terminal(&rp.turns[0]) {
        EventBody::TurnCompleted(r) => assert_eq!(r.denials, 1),
        other => panic!("{other:?}"),
    }
    // Sandboxed failures are tool errors, not turn failures.
    let errors = rp.turns[0]
        .iter()
        .filter(|e| matches!(&e.body, EventBody::ToolResult(r) if r.is_error))
        .count();
    assert!(
        errors >= 2,
        "{errors} failed tool results, want the sandbox failure and the denial"
    );
}

#[tokio::test]
async fn replay_ask_user_is_allowed_without_approver() {
    let rp = replay(PermissionMode::Manual, &["m18-mcp.jsonl"]).await;
    assert!(
        rp.requests.is_empty(),
        "ask_user reached the approver: {:?}",
        rp.requests
    );
    assert!(
        rp.answers.len() == 1 && rp.answers[0]["outcome"]["optionId"] == "allow",
        "{:?}",
        rp.answers
    );
    assert_eq!(final_text(&rp.turns[0]), "teal");
}

#[tokio::test]
async fn replay_plan_mode_refuses_every_request() {
    let rp = replay(PermissionMode::Plan, &["m18-review-sandbox.jsonl"]).await;
    assert!(
        rp.requests.is_empty(),
        "plan mode consulted the approver: {:?}",
        rp.requests
    );
    assert_ne!(rp.answers.len(), 0, "no requests in the fixture");
    for a in &rp.answers {
        assert_eq!(a["outcome"]["optionId"], "deny", "plan mode allowed: {a}");
    }
}

#[tokio::test]
async fn replay_final_text_is_the_last_message() {
    let rp = replay(PermissionMode::Manual, &["m18-auto.jsonl"]).await;
    let text = final_text(&rp.turns[0]);
    assert!(text.starts_with("DONE"), "{text}");
    assert!(
        streamed(&rp.turns[0]).ends_with(&text),
        "final text is not the tail of the stream"
    );
}

/// OpenCode ends the turn when a request is refused (`cancelled`) and never shows the
/// agent why: the turn goes on with the reason, up to a limit, then fails (D-090).
#[tokio::test]
async fn a_refusal_that_ends_the_turn_is_told_and_the_turn_goes_on() {
    let mut actor = opencode();
    let generation = actor.attach_detached();
    let mut rx = actor.open_turn(generation, None);
    let turn = actor.turn_id().unwrap();
    let cancelled = || -> PromptResult {
        serde_json::from_value(serde_json::json!({"stopReason": "cancelled"})).unwrap()
    };
    for _ in 0..5 {
        actor.handle(Internal::Denied {
            turn,
            call: String::new(),
            message: "outside the workspace".into(),
        });
        actor.prompt_done(turn, Prompted::Answered(cancelled()));
        assert_eq!(actor.turn_id(), Some(turn), "the turn ended on a refusal");
    }
    // Past the limit a refusal ends the turn.
    actor.handle(Internal::Denied {
        turn,
        call: String::new(),
        message: "outside the workspace".into(),
    });
    actor.prompt_done(turn, Prompted::Answered(cancelled()));
    assert_eq!(actor.turn_id(), None);
    let events = collect(&mut rx).await;
    match terminal(&events) {
        EventBody::TurnFailed(f) => assert_eq!(f.kind, FailureKind::Interrupted),
        other => panic!("{other:?}"),
    }
    // A turn the agent ends normally after a refusal completes.
    let mut rx = actor.open_turn(generation, None);
    let turn = actor.turn_id().unwrap();
    actor.handle(Internal::Denied {
        turn,
        call: String::new(),
        message: String::new(),
    });
    let done: PromptResult =
        serde_json::from_value(serde_json::json!({"stopReason": "end_turn"})).unwrap();
    actor.prompt_done(turn, Prompted::Answered(done));
    assert!(matches!(
        terminal(&collect(&mut rx).await),
        EventBody::TurnCompleted(_)
    ));
}

/// OpenCode announces a command with only its folder and says which one it is in the next
/// update. Reported at the announcement, different commands looked like one command
/// repeated, and the loop check stopped the agent.
#[tokio::test]
async fn an_announced_call_is_reported_once_it_says_what_it_does() {
    let mut actor = opencode();
    let generation = actor.attach_detached();
    let mut rx = actor.open_turn(generation, None);
    let turn = actor.turn_id().unwrap();
    let update = |actor: &mut Actor, u: Value| {
        actor.on_update(
            generation,
            &serde_json::json!({ "sessionId": "ses", "update": u }),
        );
    };
    let commands = ["git status", "ls", "npm test"];
    for id in commands {
        update(
            &mut actor,
            serde_json::json!({ "sessionUpdate": "tool_call", "toolCallId": id, "title": "shell",
                "name": "shell", "kind": "execute", "status": "pending",
                "rawInput": { "cwd": "/w" } }),
        );
    }
    for id in commands {
        update(
            &mut actor,
            serde_json::json!({ "sessionUpdate": "tool_call_update", "toolCallId": id,
                "title": id, "kind": "execute", "status": "in_progress",
                "rawInput": { "command": id, "cwd": "/w" } }),
        );
        update(
            &mut actor,
            serde_json::json!({ "sessionUpdate": "tool_call_update", "toolCallId": id,
                "status": "completed" }),
        );
    }
    let done: PromptResult =
        serde_json::from_value(serde_json::json!({"stopReason": "end_turn"})).unwrap();
    actor.prompt_done(turn, Prompted::Answered(done));
    let calls: Vec<_> = collect(&mut rx)
        .await
        .into_iter()
        .filter_map(|e| match e.body {
            EventBody::ToolCall(c) => Some(c),
            _ => None,
        })
        .collect();
    let said: Vec<_> = calls.iter().map(|c| c.input["command"].as_str()).collect();
    assert_eq!(said, commands.map(Some));
    assert!(calls.iter().all(|c| c.name == "Bash"), "{calls:?}");
    let signatures: std::collections::HashSet<_> = calls.iter().map(|c| &c.signature).collect();
    assert_eq!(signatures.len(), commands.len());
}

/// D-093: OpenCode reports the session's cost in `usage_update`; a turn's cost is what
/// it added, so an API pool's budget counts it once.
#[tokio::test]
async fn a_turn_costs_what_the_session_cost_grew_by() {
    let mut actor = opencode();
    let generation = actor.attach_detached();
    let cost = |usd: f64| {
        serde_json::json!({"sessionId": "ses", "update": {"sessionUpdate": "usage_update",
            "cost": {"amount": usd, "currency": "USD"}, "size": 200_000, "used": 9958}})
    };
    let done = || -> PromptResult {
        serde_json::from_value(serde_json::json!({"stopReason": "end_turn"})).unwrap()
    };
    let mut spent = Vec::new();
    for total in [0.25, 0.75] {
        let mut rx = actor.open_turn(generation, None);
        let turn = actor.turn_id().unwrap();
        actor.on_update(generation, &cost(total));
        actor.prompt_done(turn, Prompted::Answered(done()));
        match terminal(&collect(&mut rx).await) {
            EventBody::TurnCompleted(r) => spent.push(r.usage.cost_usd),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(spent, [Some(0.25), Some(0.5)]);
}

/// The dying process of a turn that was killed still reports the old session's cost: it
/// is not the cost of the turn that runs in the new process.
#[tokio::test]
async fn a_killed_process_does_not_change_the_next_turns_cost() {
    let mut actor = opencode();
    let cost = |usd: f64| {
        serde_json::json!({"sessionId": "ses", "update": {"sessionUpdate": "usage_update",
            "cost": {"amount": usd, "currency": "USD"}, "size": 200_000, "used": 9958}})
    };
    let old = actor.attach_detached();
    actor.on_update(old, &cost(0.5));
    actor.kill(old);
    let new = actor.attach_detached();
    let mut rx = actor.open_turn(new, None);
    let turn = actor.turn_id().unwrap();
    actor.on_update(new, &cost(0.1));
    actor.on_update(old, &cost(0.55));
    let done: PromptResult =
        serde_json::from_value(serde_json::json!({"stopReason": "end_turn"})).unwrap();
    actor.prompt_done(turn, Prompted::Answered(done));
    match terminal(&collect(&mut rx).await) {
        EventBody::TurnCompleted(r) => assert_eq!(r.usage.cost_usd, Some(0.1)),
        other => panic!("{other:?}"),
    }
}

/// A turn stopped just as the CLI ends it with an answer that is not the document asked
/// for is over: nothing is asked again.
#[tokio::test]
async fn a_stopped_turn_asks_for_no_repair() {
    let mut actor = opencode();
    let generation = actor.attach_detached();
    let schema = crate::schema::Schema::compile(&serde_json::json!({
        "type": "object", "required": ["ok"]
    }))
    .unwrap();
    let mut rx = actor.open_turn(generation, Some(schema));
    let turn = actor.turn_id().unwrap();
    actor.handle(Internal::TurnCancelled { turn });
    let done: PromptResult =
        serde_json::from_value(serde_json::json!({"stopReason": "end_turn"})).unwrap();
    actor.prompt_done(turn, Prompted::Answered(done));
    assert_eq!(actor.turn_id(), None, "the turn went on");
    match terminal(&collect(&mut rx).await) {
        EventBody::TurnFailed(f) => assert_eq!(f.kind, FailureKind::Timeout),
        other => panic!("{other:?}"),
    }
}

/// Seen live with agy, twice: a refused command ended the turn with no answer, and the plan
/// that came when it was asked again had one quote too many. It is asked once more.
#[tokio::test]
async fn an_answer_is_repaired_after_an_empty_one() {
    let mut actor = opencode();
    let generation = actor.attach_detached();
    let schema = crate::schema::Schema::compile(&serde_json::json!({
        "type": "object", "required": ["ok"]
    }))
    .unwrap();
    let mut rx = actor.open_turn(generation, Some(schema));
    let turn = actor.turn_id().unwrap();
    for answer in ["", r#"{"ok": "a "b""}"#, r#"{"ok": 1}"#] {
        assert_eq!(actor.turn_id(), Some(turn), "ended before {answer:?}");
        actor.on_update(
            generation,
            &serde_json::json!({"sessionId": "ses", "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": answer}}}),
        );
        let done: PromptResult =
            serde_json::from_value(serde_json::json!({"stopReason": "end_turn"})).unwrap();
        actor.prompt_done(turn, Prompted::Answered(done));
    }
    match terminal(&collect(&mut rx).await) {
        EventBody::TurnCompleted(r) => {
            assert_eq!(r.structured, Some(serde_json::json!({"ok": 1})));
        }
        other => panic!("{other:?}"),
    }
}

/// A long session keeps no process that ended, only the one in use.
#[tokio::test]
async fn ended_processes_are_forgotten() {
    let mut actor = opencode();
    for _ in 0..3 {
        let generation = actor.attach_detached();
        actor.handle(Internal::Routed { generation });
    }
    let last = actor.attach_detached();
    actor.drop_ended();
    assert_eq!(actor.generation_ids(), [last]);
}

/// An `OpenCode` session without a process.
fn opencode() -> Actor {
    Actor::new(
        Arc::new(Cli::OpenCode(OpenCodeOptions::default())),
        fixture_spec(
            PermissionMode::AcceptEdits,
            Arc::new(ReplayApprover::default()),
        ),
        RawLog::discard(),
        SessionRef {
            runtime: crate::opencode::NAME.into(),
            id: "ses".into(),
        },
    )
}

/// #538, D-102: a registry agent is set to its asking mode when it has one; without one
/// it keeps its own mode only when confined, and does not start on the host.
#[test]
fn a_registry_agent_asks_or_runs_only_confined() {
    use super::protocol::ConfigOption;
    let modes = |values: &[&str]| -> Vec<ConfigOption> {
        serde_json::from_value(serde_json::json!([{
            "id": "mode",
            "currentValue": "auto",
            "options": values.iter().map(|v| serde_json::json!({ "value": v })).collect::<Vec<_>>(),
        }]))
        .unwrap()
    };
    let actor = |cli: Cli, confined: bool| {
        let mut spec = fixture_spec(PermissionMode::Manual, Arc::new(ReplayApprover::default()));
        if confined {
            spec.confine = Some(Arc::new(Ok));
        }
        let session = SessionRef {
            runtime: crate::generic::NAME.into(),
            id: String::new(),
        };
        Actor::new(Arc::new(cli), spec, RawLog::discard(), session)
    };
    let generic = || {
        Cli::Generic(crate::generic::GenericOptions::new(
            "qwen".into(),
            vec!["--acp".into()],
            "0".into(),
        ))
    };
    let qwen = modes(&["plan", "default", "auto-edit", "auto", "yolo"]);
    let own = modes(&["agent", "plan", "ask"]);
    assert_eq!(
        actor(generic(), false).mode(&qwen).unwrap(),
        Some("default")
    );
    assert_eq!(actor(generic(), true).mode(&own).unwrap(), None);
    assert_eq!(actor(generic(), true).mode(&[]).unwrap(), None);
    let host = actor(generic(), false).mode(&own).unwrap_err().to_string();
    assert!(host.contains("only confined"), "{host}");
    assert!(actor(generic(), false).mode(&[]).is_err());
    assert_eq!(
        actor(Cli::Agy(AgyOptions::default()), false)
            .mode(&own)
            .unwrap(),
        Some("default"),
        "a native CLI keeps its working mode"
    );
}

/// D-107: Cursor CLI (build 2026.12.10, as recorded) announces a call before its input,
/// repeats only the title in a permission request, and ends a refused call as
/// `completed` with nothing in it.
#[tokio::test]
async fn cursor_cli_calls_are_reported_with_their_input_and_outcome() {
    let approver = Arc::new(ReplayApprover::default());
    let mut spec = fixture_spec(PermissionMode::AcceptEdits, approver.clone());
    spec.confine = Some(Arc::new(Ok));
    let mut actor = Actor::new(
        Arc::new(Cli::CursorDated(crate::cursor::CursorOptions::default())),
        spec,
        RawLog::discard(),
        SessionRef {
            runtime: crate::cursor::NAME.into(),
            id: "ses".into(),
        },
    );
    let generation = actor.attach_detached();
    let mut rx = actor.open_turn(generation, None);
    let turn = actor.turn_id().unwrap();
    let update = |actor: &mut Actor, u: Value| {
        actor.on_update(
            generation,
            &serde_json::json!({ "sessionId": "ses", "update": u }),
        );
    };
    let call = |id: &str, title: &str, kind: &str, input: Value| {
        serde_json::json!({ "sessionUpdate": "tool_call", "toolCallId": id, "title": title,
            "kind": kind, "status": "pending", "rawInput": input })
    };
    let more = |id: &str, mut rest: Value| {
        rest["sessionUpdate"] = "tool_call_update".into();
        rest["toolCallId"] = id.into();
        rest
    };
    let nothing = || serde_json::json!({});

    update(&mut actor, call("e\nfc", "Edit File", "edit", nothing()));
    update(
        &mut actor,
        more(
            "e\nfc",
            serde_json::json!({ "title": "Edit `/w/a.txt`", "rawInput": { "path": "/w/a.txt" },
                "locations": [{ "path": "/w/a.txt" }] }),
        ),
    );
    update(
        &mut actor,
        more("e\nfc", serde_json::json!({ "status": "in_progress" })),
    );
    update(
        &mut actor,
        more("e\nfc", serde_json::json!({ "status": "completed" })),
    );

    update(
        &mut actor,
        call(
            "c",
            "`echo denied`",
            "execute",
            serde_json::json!({ "command": "echo denied" }),
        ),
    );
    let ask = |id: &str, title: &str, kind: &str, options: Value| {
        serde_json::json!({ "sessionId": "ses", "options": options, "toolCall":
            { "toolCallId": id, "title": title, "kind": kind, "status": "pending" } })
    };
    let options = serde_json::json!([
        { "optionId": "allow-once", "kind": "allow_once" },
        { "optionId": "reject-once", "kind": "reject_once" },
    ]);
    let question = serde_json::json!([
        { "optionId": "red", "kind": "allow_once" },
        { "optionId": "__ask_question_skip__", "kind": "reject_once" },
    ]);
    let mut answers = Vec::new();
    for request in [
        ask("c", "`echo denied`", "execute", options.clone()),
        // A request can arrive before its call.
        ask("early", "`echo ok`", "execute", options.clone()),
        ask("m", "openchef-ask_user: ask_user", "other", options),
        ask("q", "Which colour?", "other", question),
    ] {
        let (reply, answer) = oneshot::channel();
        actor.on_permission(generation, &request, &CancellationToken::new(), reply);
        let answer = answer.await.unwrap().unwrap();
        answers.push(answer["outcome"]["optionId"].as_str().unwrap().to_owned());
        while let Ok(m) = actor.internal_rx.try_recv() {
            actor.handle(m);
        }
    }
    assert_eq!(
        answers,
        [
            "reject-once",
            "allow-once",
            "allow-once",
            "__ask_question_skip__"
        ]
    );
    update(
        &mut actor,
        more("c", serde_json::json!({ "status": "completed" })),
    );
    update(
        &mut actor,
        more(
            "early",
            serde_json::json!({ "status": "completed", "title": "`echo ok`", "kind": "execute",
                "rawOutput": { "exitCode": 3, "stdout": "ok\n", "stderr": "bad\n" } }),
        ),
    );
    actor.prompt_done(
        turn,
        Prompted::Answered(
            serde_json::from_value(serde_json::json!({ "stopReason": "end_turn" })).unwrap(),
        ),
    );

    let commands: Vec<Option<String>> = approver
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.command.clone())
        .collect();
    // Cursor CLI's shell on Windows is not known (D-147).
    let asked = |c: &str| {
        Some(if cfg!(windows) {
            format!("unknown-shell -c '{c}'")
        } else {
            c.to_owned()
        })
    };
    assert_eq!(
        commands,
        [asked("echo denied"), asked("echo ok")],
        "OpenChef's own question needs no approval"
    );
    let events = collect(&mut rx).await;
    let mut calls = Vec::new();
    let mut results = Vec::new();
    for e in &events {
        match &e.body {
            EventBody::ToolCall(c) => calls.push((c.name.as_str(), c.input.clone())),
            EventBody::ToolResult(r) => results.push((r.is_error, r.output.as_str())),
            _ => {}
        }
    }
    assert_eq!(
        calls,
        [
            ("Edit", serde_json::json!({ "path": "/w/a.txt" })),
            ("Bash", serde_json::json!({ "command": "echo denied" })),
            ("Bash", serde_json::json!({ "command": "echo ok" })),
        ]
    );
    assert_eq!(
        results,
        [
            (true, "the file was not changed"),
            (true, "spike policy"),
            (true, "ok\nbad\n"),
        ]
    );
    match terminal(&events) {
        EventBody::TurnCompleted(r) => assert_eq!(r.denials, 1),
        other => panic!("{other:?}"),
    }
}
