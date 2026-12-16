//! R6.7b: the right column — quota per pool, the lines under each task, and the stage
//! tree mapped from a task's phases.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use openchef_api::{QuotaResult, TaskDetail, TaskWire};
use openchef_tui::tree::{Node, finished, path, stages};
use openchef_tui::{App, Msg};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use time::macros::datetime;

const A: &str = "aaaaaaaaa1";

fn wire(id: &str, kind: &str, status: &str) -> Value {
    json!({
        "id": id, "kind": kind, "mode": "isolated", "importance": "normal", "status": status,
        "prompt": "cancel a booking with a refund", "repo": "/r", "permissionMode": "manual",
        "createdAt": "2026-11-30T10:00:00Z", "updatedAt": "2026-11-30T10:00:00Z"
    })
}

fn attempt(id: i64, step: u32, role: &str, runtime: &str, status: &str) -> Value {
    json!({"id": id, "step": step, "role": role, "agent": runtime, "runtime": runtime,
           "model": "m", "pool": runtime, "status": status,
           "startedAt": "2026-11-30T10:00:00Z"})
}

fn steps(statuses: &[&str]) -> Value {
    Value::Array(
        statuses
            .iter()
            .enumerate()
            .map(|(i, s)| json!({"index": i + 1, "title": format!("step {}", i + 1), "status": s, "retries": 0}))
            .collect(),
    )
}

fn detail(kind: &str, status: &str, step_statuses: &[&str], attempts: &Value) -> TaskDetail {
    serde_json::from_value(json!({
        "task": wire(A, kind, status), "steps": steps(step_statuses), "attempts": attempts.clone(),
        "driving": true
    }))
    .unwrap()
}

fn count(nodes: &[Node; 15], n: Node) -> usize {
    nodes.iter().filter(|x| **x == n).count()
}

#[test]
fn a_new_pipeline_starts_at_the_prompt() {
    let d = detail(
        "pipeline",
        "planning",
        &[],
        &json!([attempt(1, 0, "plan", "claude", "running")]),
    );
    let nodes = stages(&d);
    assert_eq!(nodes[7], Node::Done, "the planner started: prompt sent");
    assert_eq!(nodes[8], Node::Current, "the proposal is being written");
    assert_eq!(path(&nodes), ["task", "plan", "draft", "proposal"]);
    assert_eq!(finished(&nodes), 1);
}

#[test]
fn steps_fill_the_delivery_half_in_two_groups() {
    let d = detail(
        "pipeline",
        "running",
        &["verified", "verified", "running", "pending", "pending"],
        &json!([
            attempt(1, 0, "plan", "claude", "succeeded"),
            attempt(2, 3, "implement", "claude", "running")
        ]),
    );
    let nodes = stages(&d);
    assert!(
        nodes[1..=1].iter().all(|n| *n == Node::Done),
        "the plan half is done"
    );
    assert_eq!(
        nodes[11],
        Node::Current,
        "steps 1-3 are the first group; 3 runs"
    );
    assert_eq!(
        path(&nodes),
        ["task", "delivery", "implement", "first steps"]
    );
    assert_eq!(finished(&nodes), 7, "4 plan leaves, draft, council, plan");
}

#[test]
fn a_run_task_skips_the_plan_and_a_done_task_is_full() {
    let run = detail(
        "run",
        "running",
        &["running"],
        &json!([attempt(1, 1, "implement", "codex", "running")]),
    );
    let nodes = stages(&run);
    assert_eq!(
        count(&nodes, Node::Skipped),
        7,
        "four leaves, two drafts, the plan"
    );
    assert_eq!(nodes[11], Node::Current);
    let done = detail("pipeline", "done", &["verified"], &json!([]));
    let nodes = stages(&done);
    assert_eq!((finished(&nodes), count(&nodes, Node::Current)), (15, 0));
    assert_eq!(path(&nodes), ["task"]);
}

fn screen(app: &App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| openchef_tui::view::view(app, f)).unwrap();
    let buf = t.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..h {
        let line: String = (0..w).map(|x| buf[(x, y)].symbol().to_owned()).collect();
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn quota() -> QuotaResult {
    serde_json::from_value(json!({
        "pools": [
            {"pool": "claude", "windows": [
                {"name": "five_hour", "utilization": 0.68, "resetsAt": "2026-11-30T13:42:00Z"},
                {"name": "weekly", "utilization": 0.41, "resetsAt": "2026-12-03T12:00:00Z"}],
             "exhausted": false, "sources": ["L1"], "health": "yellow"},
            {"pool": "codex", "windows": [
                {"name": "five_hour", "utilization": 0.93, "resetsAt": "2026-11-30T12:20:00Z"}],
             "exhausted": false, "sources": ["L3"], "health": "red"},
            {"pool": "agy", "windows": [], "exhausted": false, "sources": [], "health": "unknown"}
        ],
        "probes": []
    }))
    .unwrap()
}

/// Two tasks: a pipeline with two agents at work, and a run waiting for quota.
fn column_app(step_statuses: &[&str]) -> App {
    let mut app = App::default();
    app.update(Msg::Connected);
    let waiting: TaskWire = serde_json::from_value({
        let mut w = wire("bbbbbbbbb2", "run", "waiting_quota");
        w["resumeAt"] = json!("2026-11-30T13:12:00Z");
        w
    })
    .unwrap();
    let running: TaskWire = serde_json::from_value(wire(A, "pipeline", "running")).unwrap();
    app.update(Msg::Tasks(vec![running, waiting]));
    app.update(Msg::Detail(Box::new(detail(
        "pipeline",
        "running",
        step_statuses,
        &json!([
            attempt(1, 0, "plan", "claude", "succeeded"),
            attempt(2, 2, "implement", "claude", "running"),
            attempt(3, 1, "review", "codex", "running")
        ]),
    ))));
    app.update(Msg::Quota(Box::new(quota())));
    app.now = Some(datetime!(2026-11-30 12:00 UTC));
    app.cwd = "/work/repo".into();
    app
}

#[test]
fn right_column() {
    let app = column_app(&["verified", "running", "pending"]);
    insta::assert_snapshot!(screen(&app, 140, 34));
}

/// R6.6 (D-058): the right column with the console glyph set and no colours.
#[test]
fn right_column_console() {
    let mut app = column_app(&["verified", "running", "pending"]);
    app.glyphs = openchef_tui::glyphs::Glyphs::Console;
    app.no_color = true;
    insta::assert_snapshot!(screen(&app, 140, 34));
}

#[test]
fn quota_popup_only_when_asked() {
    let mut app = column_app(&["running"]);
    assert!(app.popup.is_none(), "the periodic refresh opens no box");
    typed_quota(&mut app);
    app.update(Msg::Quota(Box::new(quota())));
    assert!(app.popup.is_some() && !app.quota_popup);
}

/// D-046: `/chef` shows Chef's state when the daemon answers; Chef's pool is marked
/// in the quota column.
#[test]
fn chef_popup_and_pool_mark() {
    let mut app = column_app(&["running"]);
    let chef: openchef_api::ChefWire = serde_json::from_value(json!({
        "enabled": true, "state": "idle", "agent": "opus", "model": "claude-opus",
        "effort": "medium", "pool": "claude", "turns": 4, "rotations": 0,
        "note": "task aaaaaaaaa1 loops on cargo test", "why": ["heartbeat"]
    }))
    .unwrap();
    app.update(Msg::Chef(Box::new(chef.clone())));
    assert!(app.popup.is_none(), "the periodic refresh opens no box");
    app.chef_popup = true;
    app.update(Msg::Chef(Box::new(chef)));
    let popup = app.popup.clone().unwrap();
    assert_eq!(popup.title, "chef");
    assert!(
        popup
            .lines
            .contains(&"agent     opus (claude-opus, medium)".to_owned())
    );
    let screen = screen(&app, 140, 34);
    assert!(screen.contains("◉claude"), "{screen}");
    assert!(!screen.contains("◉codex"), "{screen}");
}

#[test]
fn stage_tree_at_rest_and_done() {
    let empty = detail("pipeline", "planning", &[], &json!([]));
    let lines = |d: &TaskDetail| {
        openchef_tui::side::stage_lines(d, false)
            .iter()
            .map(|l| l.to_string().trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    };
    insta::assert_snapshot!("tree_start", lines(&empty));
    let done = detail("pipeline", "done", &["verified", "verified"], &json!([]));
    insta::assert_snapshot!("tree_done", lines(&done));
    let run = detail("run", "running", &["running"], &json!([]));
    insta::assert_snapshot!("tree_run", lines(&run));
}

#[test]
fn countdowns() {
    let now = Some(datetime!(2026-11-30 12:00 UTC));
    let c = |t| openchef_tui::side::countdown(now, Some(t));
    assert_eq!(c(datetime!(2026-11-30 12:42 UTC)), "42m");
    assert_eq!(c(datetime!(2026-11-30 13:42 UTC)), "1h42m");
    assert_eq!(c(datetime!(2026-12-03 12:00 UTC)), "3d");
    assert_eq!(c(datetime!(2026-11-30 11:00 UTC)), "0m", "a past reset");
    assert_eq!(
        openchef_tui::side::countdown(None, Some(datetime!(2026-11-30 12:42 UTC))),
        ""
    );
}

fn pool(utilization: f64, reserve: Option<f64>) -> openchef_api::PoolQuota {
    let mut p: openchef_api::PoolQuota = serde_json::from_value(json!({
        "pool": "claude", "windows": [
            {"name": "five_hour", "utilization": utilization, "resetsAt": "2026-11-30T13:42:00Z"}],
        "exhausted": false, "sources": ["L1"], "health": "yellow"
    }))
    .unwrap();
    p.reserve = reserve;
    p
}

/// #145: Chef's pool shows the share kept for Chef as `▒` cells at the end of its bar,
/// and `reserved for Chef` once workers may no longer use it; other pools are unchanged.
#[test]
fn chef_reserve_on_its_pool() {
    let now = Some(datetime!(2026-11-30 12:00 UTC));
    let lines = |used, reserve, chef| {
        openchef_tui::side::quota_lines(&pool(used, reserve), now, chef)
            .iter()
            .map(|l| l.to_string().trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    };
    insta::assert_snapshot!("reserve_above", lines(0.5, Some(0.25), true));
    insta::assert_snapshot!("reserve_at", lines(0.75, Some(0.25), true));
    insta::assert_snapshot!("reserve_below", lines(0.9, Some(0.25), true));
    insta::assert_snapshot!("reserve_none", lines(0.9, None, false));
}

/// Live test 2026-12-07: Codex on a Plus plan reports one 30-day window named
/// `window_43200m`; the label was its first three letters (`win`) and touched the bar.
/// A window is labelled by its length, two columns and a space.
#[test]
fn a_window_is_labelled_by_its_length() {
    let now = Some(datetime!(2026-11-30 12:00 UTC));
    let p: openchef_api::PoolQuota = serde_json::from_value(json!({
        "pool": "chatgpt", "windows": [
            {"name": "window_43200m", "utilization": 0.07, "resetsAt": "2026-12-24T10:00:00Z", "duration": 2_592_000},
            {"name": "daily", "utilization": 0.5, "resetsAt": "2026-11-30T20:00:00Z", "duration": 86_400},
            {"name": "odd", "utilization": 0.5, "resetsAt": "2026-11-30T20:00:00Z"}],
        "exhausted": false, "sources": ["L1"], "health": "green"
    }))
    .unwrap();
    let lines: Vec<String> = openchef_tui::side::quota_lines(&p, now, false)
        .iter()
        .map(|l| l.to_string().trim_end().to_owned())
        .collect();
    assert!(lines[0].starts_with(" chatgpt mo █"), "{lines:?}");
    assert!(lines[1].starts_with("         1d █"), "{lines:?}");
    assert!(lines[2].starts_with("         od █"), "{lines:?}");
}

/// #503: a step held off because its pools are full waits for a session, not for quota:
/// no countdown to a reset that does not exist.
#[test]
fn a_wait_for_a_free_session_is_not_a_quota_wait() {
    let mut w = wire("bbbbbbbbb2", "run", "waiting_quota");
    w["resumeAt"] = json!("2026-11-30T12:00:30Z");
    w["reason"] = json!(
        "no eligible agent: pinned agent \"haiku\" cannot take the step now (haiku: claude is full (2/2 sessions))"
    );
    let t: TaskWire = serde_json::from_value(w).unwrap();
    let now = Some(datetime!(2026-11-30 12:00 UTC));
    let text = |t: &TaskWire| {
        openchef_tui::side::task_lines(t, None, now)
            .iter()
            .map(ToString::to_string)
            .collect::<String>()
    };
    assert_eq!(text(&t), "   ⏸ waiting for a free session");

    let mut quota = t.clone();
    quota.reason = Some("no eligible agent: claude is out of quota".to_owned());
    quota.resume_at = Some("2026-11-30T13:12:00Z".to_owned());
    assert_eq!(
        text(&quota),
        "   ⏸ quota · 1h12m",
        "a real quota wait keeps its countdown"
    );
}

/// `/quota`, typed and entered.
fn typed_quota(app: &mut App) {
    for c in "/quota".chars() {
        app.update(Msg::Key(crossterm::event::KeyCode::Char(c).into()));
    }
    app.update(Msg::Key(crossterm::event::KeyCode::Enter.into()));
}
