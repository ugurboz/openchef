//! D-043: the TUI's behaviour as plain data: messages in, state and daemon calls out,
//! and the screens as `TestBackend` snapshots.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use openchef_api::{TaskDetail, TaskWire};
use openchef_core::TaskId;
use openchef_engine::{Event, EventKind};
use openchef_tui::{App, Cmd, Focus, Link, Msg};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

const A: &str = "aaaaaaaaa1";
const B: &str = "bbbbbbbbb2";

fn task(id: &str, status: &str, created: &str, prompt: &str) -> TaskWire {
    serde_json::from_value(json!({
        "id": id, "kind": "pipeline", "mode": "team", "importance": "high", "status": status,
        "prompt": prompt, "repo": "/r", "permissionMode": "manual",
        "createdAt": created, "updatedAt": created
    }))
    .unwrap()
}

fn detail(id: &str) -> TaskDetail {
    serde_json::from_value(json!({
        "task": serde_json::to_value(task(id, "running", "2026-11-30T10:00:00Z", "add rate limiting")).unwrap(),
        "steps": [{"index": 1, "title": "one", "status": "verified", "retries": 0},
                  {"index": 2, "title": "two", "status": "running", "retries": 0}],
        "attempts": [], "debate_turns": 2, "debate_budget": 8, "driving": true
    }))
    .unwrap()
}

fn key(code: KeyCode) -> Msg {
    Msg::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ev(id: &str, kind: EventKind) -> Event {
    Event::new(
        &id.parse::<TaskId>().unwrap(),
        time::OffsetDateTime::UNIX_EPOCH,
        kind,
    )
}

fn notice(id: &str, text: &str) -> Event {
    let mut e = ev(id, EventKind::Notice);
    e.message = Some(text.into());
    e
}

/// An app connected to a daemon with two tasks, the task list focused.
fn connected() -> App {
    let mut app = App::default();
    assert_eq!(
        app.update(Msg::Connected),
        [
            Cmd::RefreshTasks,
            Cmd::RefreshApprovals,
            Cmd::Quota,
            Cmd::Chef,
            Cmd::Away,
            Cmd::GetConfig,
            Cmd::WatchApprovals(String::new()),
            Cmd::Clis,
            Cmd::ChatList {
                dir: String::new(),
                resume: true
            }
        ],
        "D-068: the TUI shows its folder's requests"
    );
    // The home screen's list of earlier conversations: none yet.
    app.update(Msg::Conversations {
        list: Vec::new(),
        resume: true,
    });
    assert_eq!(
        app.update(Msg::Tasks(vec![
            task(B, "done", "2026-11-30T09:00:00Z", "older but finished"),
            task(A, "running", "2026-11-30T08:00:00Z", "add rate limiting"),
        ])),
        [Cmd::Watch(A.into()), Cmd::Get(A.into())],
        "the running task is followed for the centre"
    );
    assert_eq!(app.focus, Focus::Input, "the input has the keys at start");
    app.update(key(KeyCode::Tab));
    assert_eq!(app.focus, Focus::List);
    app
}

#[test]
fn unfinished_tasks_come_first_and_the_selection_is_kept() {
    let mut app = connected();
    assert_eq!(app.tasks[0].id, A, "running before done");
    app.update(key(KeyCode::Down));
    assert_eq!(app.selected_task().unwrap().id, B);
    app.update(Msg::Tasks(vec![
        task(B, "done", "2026-11-30T09:00:00Z", "x"),
        task(A, "running", "2026-11-30T08:00:00Z", "x"),
        task("ccccccccc3", "running", "2026-11-30T11:00:00Z", "new"),
    ]));
    assert_eq!(
        app.selected_task().unwrap().id,
        B,
        "a refresh keeps the selection"
    );
    app.update(key(KeyCode::Char('j')));
    assert_eq!(
        app.selected_task().unwrap().id,
        B,
        "the last row stays selected"
    );
}

#[test]
fn opening_watches_and_switching_unwatches() {
    let mut app = connected();
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        [
            Cmd::Unwatch(A.into()),
            Cmd::Watch(A.into()),
            Cmd::Get(A.into())
        ],
        "watched for the centre already: watched again for the replay"
    );
    assert_eq!(app.focus, Focus::Task);
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        Vec::new(),
        "keys go to the task now"
    );
    app.update(key(KeyCode::Left));
    assert_eq!(app.focus, Focus::List);
    assert_eq!(app.update(key(KeyCode::Enter)), Vec::new(), "already open");
    app.update(key(KeyCode::Left));
    app.update(key(KeyCode::Down));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        [Cmd::Watch(B.into()), Cmd::Get(B.into())],
        "the running task stays watched for the centre"
    );
}

#[test]
fn events_replay_then_follow_and_scrolling_holds_still() {
    let mut app = connected();
    app.update(key(KeyCode::Enter));
    app.update(Msg::Watched {
        id: A.into(),
        events: (0..30).map(|i| notice(A, &format!("past {i}"))).collect(),
        omitted: 5,
    });
    let o = app.opened.as_ref().unwrap();
    assert_eq!(o.transcript.len(), 31, "the omitted note and 30 events");
    app.update(Msg::Event(Box::new(notice(B, "another task"))));
    assert_eq!(app.opened.as_ref().unwrap().transcript.len(), 31);
    app.update(key(KeyCode::PageUp));
    let back = app.opened.as_ref().unwrap().back;
    assert!(back > 0);
    app.update(Msg::Event(Box::new(notice(A, "live"))));
    assert_eq!(
        app.opened.as_ref().unwrap().back,
        back + 1,
        "a scrolled view keeps its place"
    );
    app.update(key(KeyCode::End));
    assert_eq!(app.opened.as_ref().unwrap().back, 0, "End follows again");
    app.update(key(KeyCode::Home));
    assert_eq!(app.opened.as_ref().unwrap().back, 32);
    let mut status = ev(A, EventKind::TaskStatus);
    status.status = Some("done".into());
    assert_eq!(
        app.update(Msg::Event(Box::new(status))),
        [Cmd::Get(A.into()), Cmd::RefreshTasks],
        "a status change refreshes the header and the list"
    );
}

#[test]
fn ticks_refresh_only_while_connected_and_reconnects_watch_again() {
    let mut app = connected();
    app.update(key(KeyCode::Enter));
    assert_eq!(
        app.update(Msg::Tick),
        [Cmd::RefreshTasks, Cmd::RefreshApprovals, Cmd::Get(A.into())]
    );
    app.update(Msg::Disconnected("gone".into()));
    assert_eq!(app.link, Link::Down("gone".into()));
    assert_eq!(app.update(Msg::Tick), Vec::new());
    assert_eq!(
        app.update(Msg::Connected),
        [
            Cmd::RefreshTasks,
            Cmd::RefreshApprovals,
            Cmd::Quota,
            Cmd::Chef,
            Cmd::Away,
            Cmd::GetConfig,
            Cmd::WatchApprovals(String::new()),
            Cmd::Clis,
            Cmd::Watch(A.into()),
            Cmd::Get(A.into()),
            Cmd::ChatList {
                dir: String::new(),
                resume: true
            }
        ]
    );
}

fn ctrl(c: char) -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

/// D-047: ctrl+c twice leaves, as Claude Code; the first clears a typed line or warns.
#[test]
fn quitting_takes_ctrl_c_twice_and_never_cancels() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    app.now = Some(t0);
    assert_eq!(app.update(ctrl('c')), Vec::new());
    assert!(!app.quit, "one press only warns");
    assert_eq!(app.notice.as_deref(), Some(openchef_tui::app::QUIT_HINT));
    app.now = Some(t0 + time::Duration::seconds(1));
    assert_eq!(app.update(ctrl('c')), Vec::new(), "leaving cancels nothing");
    assert!(app.quit);

    let mut app = connected();
    app.now = Some(t0);
    app.update(ctrl('c'));
    app.now = Some(t0 + time::Duration::seconds(3));
    app.update(ctrl('c'));
    assert!(!app.quit, "too late: the second press warns again");

    // #151: the warning leaves with its window, so it never asks for a press that
    // would only warn again; a notice of its own stays.
    let mut app = connected();
    app.now = Some(t0);
    app.update(ctrl('c'));
    app.now = Some(t0 + time::Duration::seconds(1));
    app.update(Msg::Tick);
    assert_eq!(app.notice.as_deref(), Some(openchef_tui::app::QUIT_HINT));
    app.now = Some(t0 + time::Duration::seconds(3));
    app.update(Msg::Tick);
    assert_eq!(app.notice, None, "the hint outlived its window");
    app.notice = Some("request 1 allowed".into());
    app.update(Msg::Tick);
    assert_eq!(app.notice.as_deref(), Some("request 1 allowed"));

    let mut app = connected();
    for c in "q".chars() {
        app.update(key(KeyCode::Char(c)));
    }
    assert!(!app.quit, "q is a letter, typed into the input");
    assert_eq!(app.input.text(), "q");
    app.update(ctrl('c'));
    assert_eq!(app.input.text(), "", "ctrl+c clears a typed line first");
    assert!(!app.quit);
    app.update(ctrl('d'));
    app.update(ctrl('d'));
    assert!(app.quit, "ctrl+d twice on an empty line leaves too");
}

/// An error's reasons on lines of their own stay on the one notice line.
#[test]
fn a_notice_keeps_the_reasons_on_its_next_lines() {
    let mut app = connected();
    app.notice = Some(
        "not saved: invalid configuration:\n  - chef.spare_below: must not be below chef.reserve"
            .into(),
    );
    let s = screen(&app, 140, 20);
    assert!(
        s.contains("invalid configuration: - chef.spare_below: must not be below chef.reserve"),
        "{s}"
    );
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

/// A live task: header, a step, a tool call, streamed text and verification.
fn live() -> App {
    let mut app = connected();
    app.update(key(KeyCode::Enter));
    app.update(Msg::Detail(Box::new(detail(A))));
    let mut step = ev(A, EventKind::StepStarted);
    (step.step, step.message) = (Some(2), Some("two".into()));
    let mut call = ev(A, EventKind::Agent);
    call.runtime = Some(openchef_runtime::Event {
        at: time::OffsetDateTime::UNIX_EPOCH,
        body: openchef_runtime::EventBody::ToolCall(openchef_runtime::ToolCall {
            id: String::new(),
            name: "Bash".into(),
            input: json!({"command": "cargo test"}),
            signature: String::new(),
        }),
    });
    let text = |t: &str| {
        let mut e = ev(A, EventKind::Agent);
        e.runtime = Some(openchef_runtime::Event {
            at: time::OffsetDateTime::UNIX_EPOCH,
            body: openchef_runtime::EventBody::Text(t.into()),
        });
        e
    };
    app.update(Msg::Watched {
        id: A.into(),
        events: vec![step, call, text("All tests "), text("pass.\nDone")],
        omitted: 0,
    });
    app
}

#[test]
fn wide_screen() {
    insta::assert_snapshot!(screen(&live(), 100, 16));
}

#[test]
fn narrow_screen_shows_one_pane() {
    let mut app = live();
    insta::assert_snapshot!("narrow_task", screen(&app, 60, 12));
    app.update(key(KeyCode::Left));
    insta::assert_snapshot!("narrow_list", screen(&app, 60, 12));
}

#[test]
fn disconnected_banner() {
    let mut app = connected();
    app.update(Msg::Disconnected("connection refused".into()));
    insta::assert_snapshot!(screen(&app, 90, 8));
}

/// Types `text` and presses Enter; the daemon calls, without the history write.
fn typed(app: &mut App, text: &str) -> Vec<Cmd> {
    let mut cmds = Vec::new();
    for c in text.chars() {
        cmds.extend(app.update(key(KeyCode::Char(c))));
    }
    cmds.extend(app.update(key(KeyCode::Enter)));
    cmds.retain(|c| !matches!(c, Cmd::Remember(_)));
    cmds
}

/// #318: `/agent` takes only a configured agent (or `auto`), as `/importance` takes
/// only its words; an unknown name would start a task that stops at once.
#[test]
fn agent_must_be_configured() {
    let mut app = connected();
    app.agent_names = vec!["opus".into(), "gpt".into()];
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "agent nosuch");
    assert_eq!(app.options.agent, None);
    assert_eq!(
        app.notice.as_deref(),
        Some("/agent must be auto or one of: opus, gpt")
    );
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "agent gpt");
    assert_eq!(app.options.agent.as_deref(), Some("gpt"));
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "agent auto");
    assert_eq!(app.options.agent, None);
}

/// R7.O4: plain text goes to Chef in the TUI's directory, with the options set by
/// slash commands (D-080: there is no `/run`; Chef starts the work).
#[test]
fn a_request_goes_to_chef_with_the_options() {
    let mut app = connected();
    app.cwd = "/work/repo".into();
    app.update(key(KeyCode::Char('/')));
    assert_eq!((app.focus, app.input.text()), (Focus::Input, "/"));
    assert_eq!(typed(&mut app, "mode team"), Vec::new());
    assert_eq!(app.focus, Focus::Input, "the input keeps the keys");
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "importance high");
    assert_eq!(
        typed(&mut app, "add rate limiting"),
        [Cmd::ChatSend {
            dir: "/work/repo".into(),
            conversation: None,
            text: "add rate limiting".into(),
            choices: openchef_api::ChatChoices {
                mode: Some("team".into()),
                importance: Some("high".into()),
                ..openchef_api::ChatChoices::default()
            },
        }],
        "Chef gets the choices set so far (#147)"
    );
    assert_eq!(app.options_summary(), "team · high");
}

#[test]
fn slash_commands_act_on_the_opened_task_and_report_mistakes() {
    let mut app = connected();
    app.update(key(KeyCode::Char('/')));
    assert_eq!(typed(&mut app, "cancel"), Vec::new());
    assert_eq!(app.notice.as_deref(), Some("open a task to cancel it"));
    app.update(key(KeyCode::Tab));
    app.update(key(KeyCode::Enter));
    app.update(key(KeyCode::Char('/')));
    assert_eq!(typed(&mut app, "retry"), [Cmd::Retry(A.into())]);
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "mode solo");
    assert!(app.notice.as_deref().unwrap().contains("isolated, team"));
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "help");
    assert!(app.popup.is_some());
    assert_eq!(app.update(key(KeyCode::Char('q'))), Vec::new());
    assert!(
        app.popup.is_none() && !app.quit,
        "a key closes the box and does nothing else"
    );
}

/// #247: a line the user sends clears the notice an earlier one left.
#[test]
fn a_new_line_clears_an_old_notice() {
    let mut app = connected();
    typed(&mut app, "/nope");
    assert!(app.notice.as_deref().unwrap().contains("unknown command"));
    typed(&mut app, "/quota");
    assert_eq!(app.notice, None, "the old mistake is gone");
    typed(&mut app, "/mode solo");
    assert!(app.notice.as_deref().unwrap().contains("isolated, team"));
}

fn type_only(app: &mut App, text: &str) {
    for c in text.chars() {
        app.update(key(KeyCode::Char(c)));
    }
}

/// D-047: `↑` recalls earlier inputs; the `/` popup is moved with arrows, completed with
/// `tab`, run with `enter`, hidden with `esc`.
#[test]
fn history_and_completion_in_the_input_line() {
    let mut app = connected();
    type_only(&mut app, "first request");
    assert_eq!(
        app.update(key(KeyCode::Enter)).first(),
        Some(&Cmd::Remember("first request".into())),
        "a submitted line is kept for later sessions"
    );
    app.update(key(KeyCode::Up));
    assert_eq!(app.input.text(), "first request");
    app.update(ctrl('u'));
    type_only(&mut app, "/imp");
    app.update(key(KeyCode::Tab));
    assert_eq!(app.input.text(), "/importance ", "an argument follows");
    app.update(key(KeyCode::Esc));
    assert_eq!(app.focus, Focus::Input);

    app.update(ctrl('u'));
    type_only(&mut app, "/m");
    let names: Vec<&str> = app.menu().iter().map(|c| c.0).collect();
    assert_eq!(names, ["/mode", "/model", "/memory", "/merge"]);
    app.update(key(KeyCode::Down));
    assert_eq!(app.completion, 1);
    app.update(key(KeyCode::Up));
    app.update(key(KeyCode::Up));
    assert_eq!(app.completion, 3, "the selection wraps");
    app.update(key(KeyCode::Up));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        [Cmd::Remember("/memory".into()), Cmd::GetMemory],
        "enter runs a command without an argument"
    );
    app.update(key(KeyCode::Esc));

    type_only(&mut app, "/chef");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        [Cmd::Remember("/chef".into()), Cmd::Chef],
        "an optional argument runs the bare command"
    );
    assert_eq!(app.input.text(), "", "and clears the line");
    app.update(key(KeyCode::Esc));

    type_only(&mut app, "/");
    app.update(key(KeyCode::Esc));
    assert!(app.menu().is_empty(), "esc hides the popup");
    app.update(key(KeyCode::Up));
    assert_eq!(
        app.input.text(),
        "/chef",
        "with it hidden, ↑ is history again"
    );
}

/// `/chef codex` chooses the CLI Chef runs on, `/chef auto` leaves it to `OpenChef`.
#[test]
fn chef_takes_the_cli_it_runs_on() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    let codex = Cmd::SetChef(Some("codex".into()));
    assert_eq!(typed(&mut app, "/chef codex"), [codex]);
    assert!(screen(&app, 100, 24).contains("Chef runs on codex from its next turn"));
    assert_eq!(typed(&mut app, "/chef auto"), [Cmd::SetChef(None)]);
    assert_eq!(typed(&mut app, "/chef off"), [], "D-062");
    assert!(screen(&app, 100, 24).contains("Chef cannot be switched off"));
}

#[test]
fn typing_a_command_shows_completions() {
    let mut app = connected();
    app.update(key(KeyCode::Char('/')));
    app.update(key(KeyCode::Char('m')));
    insta::assert_snapshot!(screen(&app, 90, 14));
}

#[test]
fn help_popup() {
    let mut app = connected();
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "help");
    let shown = screen(&app, 100, 24);
    // Enter talks to Chef since the office (#363); it no longer starts a pipeline.
    assert!(shown.contains("Type to talk to Chef"), "{shown}");
    assert!(!shown.contains("start a pipeline"), "{shown}");
    assert!(!shown.contains("/run"), "D-080: /run is gone\n{shown}");
    insta::assert_snapshot!(shown);
}

/// A letter that closes a box is typed too: `/quota` right after `/help` runs `/quota`
/// instead of sending `quota` to Chef (#361). esc and the arrows only close it.
#[test]
fn a_letter_that_closes_a_box_is_typed() {
    let mut app = connected();
    app.update(Msg::Resize(60));
    typed(&mut app, "/help");
    app.update(key(KeyCode::Esc));
    assert!(app.popup.is_none());
    assert_eq!(app.input.text(), "", "esc closes without typing");
    typed(&mut app, "/help");
    assert!(app.popup.is_some());
    app.update(key(KeyCode::Char('/')));
    assert!(app.popup.is_none(), "the letter closes the box");
    assert_eq!(app.input.text(), "/");
}

/// `/help` on a 24-row terminal has more lines than fit: the arrows and page keys
/// scroll to its last lines, any other key closes it; on a tall terminal any key does.
#[test]
fn a_long_popup_scrolls() {
    let mut app = connected();
    typed(&mut app, "/help");
    // The box holds 97 columns here; a longer line takes a second row.
    let lines: usize = app
        .popup
        .as_ref()
        .unwrap()
        .lines
        .iter()
        .map(|l| l.chars().count().div_ceil(97).max(1))
        .sum();
    let first = screen(&app, 100, 24);
    assert!(!first.contains("ctrl+c twice /quit"), "{first}");
    app.update(key(KeyCode::End));
    let last = screen(&app, 100, 24);
    assert!(last.contains("ctrl+c twice /quit"), "{last}");
    assert!(last.contains("/quit"), "{last}");
    assert!(last.contains(&format!("–{lines} of {lines} ")), "{last}");
    let end = app.popup.as_ref().unwrap().scroll;
    app.update(key(KeyCode::PageUp));
    assert!(
        app.popup.as_ref().unwrap().scroll < end,
        "page up scrolls back"
    );
    app.update(key(KeyCode::Home));
    assert_eq!(app.popup.as_ref().unwrap().scroll, 0);
    assert!(screen(&app, 100, 24).contains(&format!(" 1–15 of {lines} ")));
    app.update(key(KeyCode::Down));
    assert_eq!(app.popup.as_ref().unwrap().scroll, 1);
    app.update(key(KeyCode::Esc));
    assert!(app.popup.is_none(), "another key closes it");

    app.update(Msg::Resize(60));
    typed(&mut app, "/help");
    let tall = screen(&app, 100, 60);
    assert!(tall.contains("any key closes"), "{tall}");
    app.update(key(KeyCode::Down));
    assert!(app.popup.is_none(), "a box that fits closes on any key");
}

fn request(id: i64, kind: &str, summary: &str, options: &[&str]) -> openchef_core::Approval {
    serde_json::from_value(json!({
        "id": id, "task": A, "agent": "opus", "kind": kind, "status": "pending",
        "tool": (kind == "command").then_some("Bash"), "summary": summary,
        "options": options, "created_at": "2026-11-30T10:00:00Z",
        "expires_at": "2026-11-30T10:15:00Z"
    }))
    .unwrap()
}

/// A task's events show what an agent asked to do and how it was settled (they were
/// empty lines; found in a real terminal).
#[test]
fn approval_events_name_the_request() {
    let id: TaskId = A.parse().unwrap();
    let mut asked = Event::new(
        &id,
        time::OffsetDateTime::UNIX_EPOCH,
        EventKind::ApprovalRequested,
    );
    asked.agent = Some("sonnet".into());
    asked.approval = Some(request(3, "command", "chmod +x greet.sh", &[]));
    let mut settled = request(3, "command", "chmod +x greet.sh", &[]);
    settled.status = openchef_core::ApprovalStatus::Allowed;
    settled.decided_by = Some(openchef_core::DecidedBy::User);
    let mut decided = Event::new(
        &id,
        time::OffsetDateTime::UNIX_EPOCH,
        EventKind::ApprovalDecided,
    );
    decided.approval = Some(settled);
    let mut t = openchef_tui::transcript::Transcript::default();
    t.push(&asked);
    t.push(&decided);
    let text: Vec<String> = t.lines().iter().map(ToString::to_string).collect();
    assert_eq!(
        text,
        [
            "  ? sonnet asks: Bash chmod +x greet.sh",
            "  · decided: allowed by user: chmod +x greet.sh"
        ]
    );
    // #342, #316: the event line and `ctrl+e` name the request too, at the user's
    // local time.
    let utc3 = time::UtcOffset::from_hms(3, 0, 0).unwrap();
    assert_eq!(
        openchef_tui::footer::happening(&asked, utc3).as_deref(),
        Some(format!("03:00 {A} sonnet asks: Bash chmod +x greet.sh").as_str())
    );
    assert_eq!(
        openchef_tui::footer::happening(&decided, utc3).as_deref(),
        Some(format!("03:00 {A} decided: allowed by user: chmod +x greet.sh").as_str())
    );
}

/// #175: a request Chef hands to the user is one request, shown as handed over, not
/// asked twice; a reviewer's structured answer is summed up by the review line, not
/// printed raw.
#[test]
fn a_handed_over_request_and_a_reviewers_answer_are_shown_once() {
    let mut app = connected();
    app.update(key(KeyCode::Enter));
    app.update(Msg::Detail(Box::new(detail(A))));
    let pytest = "/bin/zsh -lc 'pytest -q'";
    let asked = |chef: bool| {
        let mut e = ev(A, EventKind::ApprovalRequested);
        e.agent = Some("gpt".into());
        let mut r = request(4, "command", pytest, &[]);
        r.chef = chef;
        e.approval = Some(r);
        e
    };
    let mut settled = request(4, "command", pytest, &[]);
    settled.status = openchef_core::ApprovalStatus::Allowed;
    settled.decided_by = Some(openchef_core::DecidedBy::User);
    let mut decided = ev(A, EventKind::ApprovalDecided);
    decided.approval = Some(settled);
    let mut review = ev(A, EventKind::ReviewStarted);
    (review.attempt, review.agent, review.message) =
        (Some(9), Some("gpt".into()), Some("round 1".into()));
    let mut answer = ev(A, EventKind::Agent);
    answer.attempt = Some(9);
    answer.runtime = Some(openchef_runtime::Event {
        at: time::OffsetDateTime::UNIX_EPOCH,
        body: openchef_runtime::EventBody::Text(
            r#"{"findings":[{"id":"F1","severity":"nit","title":"name"}]}"#.into(),
        ),
    });
    let mut reviewed = ev(A, EventKind::ReviewFinished);
    (reviewed.attempt, reviewed.status, reviewed.message) =
        (Some(9), Some("clean".into()), Some("1 nit(s)".into()));
    app.update(Msg::Watched {
        id: A.into(),
        events: vec![asked(true), asked(false), decided, review, answer, reviewed],
        omitted: 0,
    });
    let shown = screen(&app, 100, 18);
    assert_eq!(shown.matches("gpt asks").count(), 2, "{shown}");
    assert!(
        shown.contains("gpt asks you (Chef passed it on)"),
        "{shown}"
    );
    assert!(!shown.contains("findings"), "{shown}");
    insta::assert_snapshot!(shown);
}

fn decide(id: i64, verdict: openchef_api::Verdict, text: Option<&str>) -> Cmd {
    Cmd::Decide(openchef_api::DecideParams {
        id,
        verdict,
        text: text.map(str::to_owned),
        remember: None,
    })
}

/// #107 item 2: the status line names Chef's model and effort, as `openchef chef
/// status` does, and the economy step while Chef saves quota.
#[test]
fn status_line_shows_chefs_model_and_economy_step() {
    let mut app = connected();
    let chef = openchef_api::ChefWire {
        state: "idle".into(),
        agent: Some("opus".into()),
        model: Some("claude-opus".into()),
        effort: Some("medium".into()),
        ..openchef_api::ChefWire::default()
    };
    app.update(Msg::Chef(Box::new(chef.clone())));
    let shown = screen(&app, 120, 24);
    assert!(shown.contains("◉ Chef claude-opus·medium idle"), "{shown}");
    app.update(Msg::Chef(Box::new(openchef_api::ChefWire {
        economy: Some("lower effort".into()),
        effort: Some("low".into()),
        ..chef
    })));
    let shown = screen(&app, 120, 24);
    assert!(
        shown.contains("◉ Chef claude-opus·low idle · saving quota: Chef thinks less"),
        "{shown}"
    );
    // The ladder's internal names never reach the screen (#704).
    for (step, words) in [
        ("slow heartbeat", "Chef checks in less often"),
        ("triggers only", "Chef only reacts to events"),
        ("cheaper model", "Chef uses a cheaper model"),
    ] {
        assert_eq!(openchef_tui::footer::economy_words(step), words);
    }
}

/// #317: at 80 columns the status line, the daemon banner and the task header end
/// in `…` where they are cut, not in the middle of a word.
#[test]
fn one_row_lines_cut_with_an_ellipsis() {
    let mut app = with_agents();
    app.update(Msg::Chef(Box::new(openchef_api::ChefWire {
        state: "thinking".into(),
        model: Some("claude-opus".into()),
        effort: Some("medium".into()),
        economy: Some("slow heartbeat".into()),
        ..openchef_api::ChefWire::default()
    })));
    app.update(Msg::Approvals(vec![request(7, "command", "npm test", &[])]));
    app.update(key(KeyCode::Esc));
    let rows =
        |app: &App| -> Vec<String> { screen(app, 80, 24).lines().map(str::to_owned).collect() };
    let shown = rows(&app);
    let status = shown.iter().find(|l| l.contains("◉ Chef")).unwrap();
    assert!(status.contains("… CLIs ›"), "{status}");

    app.update(Msg::Disconnected(
        "client and daemon versions differ (1 and 2); restart the daemon (openchef daemon stop)"
            .into(),
    ));
    let shown = rows(&app);
    assert!(shown[0].trim_end().ends_with('…'), "{}", shown[0]);
}

/// #238: the header of a stopped daemon only says so; the notice offers to start it.
#[test]
fn a_stopped_daemon_has_a_short_header() {
    let mut app = connected();
    app.update(Msg::Disconnected(
        openchef_api::Error::NotRunning.to_string(),
    ));
    let shown = screen(&app, 80, 24);
    let header = shown.lines().next().unwrap_or_default();
    assert_eq!(header.trim_end(), "The OpenChef service is not running");
}

/// #483: a daemon that could not start says why in the notice, short enough to read
/// at 80 columns, instead of the start-again hint that would fail the same way.
#[test]
fn a_daemon_that_did_not_start_says_why() {
    let mut app = connected();
    app.update(Msg::Disconnected(format!(
        "{}config.toml is invalid: pools.api: needs a budget",
        openchef_tui::NOT_STARTED
    )));
    let notice = app.notice.clone().unwrap_or_default();
    assert!(
        notice.starts_with("config.toml is invalid: pools.api: needs a budget"),
        "{notice}"
    );
    assert!(notice.ends_with(openchef_tui::app::START_IT), "{notice}");
    let shown = screen(&app, 80, 24);
    assert!(
        shown.contains("config.toml is invalid: pools.api: needs a budget"),
        "{shown}"
    );
}

/// #606: a daemon that went away is offered to start, by a click on the notice's
/// `Start it` (on the row it wrapped to) or by `/start`. The TUI never starts it
/// unasked, and a second ask while it starts does nothing.
#[test]
fn a_stopped_daemon_starts_when_the_user_asks() {
    let mut app = connected();
    let cmds = app.update(Msg::Disconnected("the daemon is not running".into()));
    assert!(!cmds.contains(&Cmd::StartDaemon), "never unasked: {cmds:?}");
    let (column, row) = spot_in(&app, "Start it", 120, 24);
    assert_eq!(app.update(Msg::Click(column + 1, row)), [Cmd::StartDaemon]);
    assert_eq!(
        app.notice.as_deref(),
        Some("starting the OpenChef service…")
    );
    assert!(!screen(&app, 120, 24).contains("Start it"), "asked once");
    assert_eq!(typed(&mut app, "/start"), [], "already starting");

    // A start that failed says why and offers again; at 60 columns the offer wraps to
    // the notice's second row, and the click follows it.
    app.update(Msg::Disconnected(format!(
        "{}config.toml is invalid: pools.api: needs a budget",
        openchef_tui::NOT_STARTED
    )));
    let (_, first) = spot_in(&app, "config.toml is invalid", 60, 24);
    let (column, row) = spot_in(&app, "Start it", 60, 24);
    assert_eq!(row, first + 1, "{}", screen(&app, 60, 24));
    assert_eq!(app.update(Msg::Click(column + 1, row)), [Cmd::StartDaemon]);
    app.update(Msg::Connected);
    assert_eq!(app.notice, None);
    assert!(!app.starting);

    // `/start` does the same, and says so when the daemon already runs.
    assert_eq!(typed(&mut app, "/start"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("the OpenChef service is running")
    );
    app.update(Msg::Disconnected("the daemon is not running".into()));
    assert_eq!(typed(&mut app, "/start"), [Cmd::StartDaemon]);
}

/// #704: what the user asks while the service is down is not queued to run whenever
/// it is back, maybe hours later: the text stays in the input, and the notice still
/// offers to start the service.
#[test]
fn nothing_is_sent_while_the_service_is_down() {
    let mut app = connected();
    app.update(Msg::Disconnected("the daemon is not running".into()));
    let cmds = typed(&mut app, "add a dark mode");
    assert!(
        !cmds.iter().any(|c| matches!(c, Cmd::ChatSend { .. })),
        "{cmds:?}"
    );
    assert_eq!(app.input.text(), "add a dark mode");
    assert!(!app.chat.sending);
    let notice = app.notice.clone().unwrap_or_default();
    assert!(
        notice.contains("not running") && notice.ends_with("Start it"),
        "{notice}"
    );
    let cmds = typed(&mut app, "/away");
    assert!(
        !cmds.iter().any(|c| matches!(c, Cmd::SetAway(_))),
        "{cmds:?}"
    );
    // Once it runs again, the same line goes out.
    app.update(Msg::Connected);
    app.input.set("");
    let cmds = typed(&mut app, "add a dark mode");
    assert!(
        cmds.iter().any(|c| matches!(c, Cmd::ChatSend { .. })),
        "{cmds:?}"
    );
}

/// #704: a box drawn over a popup takes the keys; the popup waits behind it.
#[test]
fn a_box_over_a_popup_takes_the_keys() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    app.now = Some(t0);
    app.update(Msg::Approvals(vec![request(
        7,
        "command",
        "cargo test",
        &[],
    )]));
    typed(&mut app, "/approvals");
    // A popup asked for earlier comes while the box is open, as a diff does.
    app.popup = Some(openchef_tui::app::Popup {
        title: "Changes".into(),
        lines: vec!["diff --git a/x b/x".into()],
        diff: true,
        scroll: 0,
    });
    assert!(app.modal.is_some());
    app.now = Some(t0 + time::Duration::seconds(1));
    assert_eq!(
        app.update(key(KeyCode::Char('1'))),
        [decide(7, openchef_api::Verdict::Allow, None)]
    );
    assert!(app.popup.is_some(), "the popup is still there behind it");
}

/// #483: `/settings` over a `config.toml` the daemon cannot read does not wait for
/// values that never come: the screen closes and the reasons open in full.
#[test]
fn settings_show_why_the_file_cannot_be_read() {
    let mut app = connected();
    let cmds = typed(&mut app, "/settings");
    assert!(cmds.contains(&Cmd::GetConfig), "{cmds:?}");
    app.update(Msg::ConfigFailed(
        "/home/u/.openchef/config.toml: invalid configuration:\n  - pools.api: needs a budget"
            .into(),
    ));
    assert!(app.modal.is_none(), "{:?}", app.modal);
    let popup = app.popup.clone().expect("the reasons open");
    assert!(
        popup
            .lines
            .iter()
            .any(|l| l == "  - pools.api: needs a budget"),
        "{:?}",
        popup.lines
    );
    let shown = screen(&app, 80, 24);
    assert!(shown.contains("pools.api: needs a budget"), "{shown}");
    assert!(!shown.contains("reading config.toml"), "{shown}");

    // A reason longer than the popup breaks between words, under its `- `.
    typed(&mut app, "/settings");
    app.update(Msg::ConfigFailed(
        "config.toml: invalid configuration:\n  - pools.anthropic_api: an api pool needs \
         daily_budget_usd or monthly_budget_usd (D-093)"
            .into(),
    ));
    let lines = app.popup.clone().expect("the reasons open").lines;
    assert!(lines.iter().all(|l| l.chars().count() <= 72), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("    ") && l.contains("(D-093)")),
        "{lines:?}"
    );

    // The quick panel's refresh keeps its panel: the reason is the notice.
    app.popup = None;
    typed(&mut app, "/quick");
    app.update(Msg::ConfigFailed("config.toml: invalid".into()));
    assert!(matches!(app.modal, Some(openchef_tui::Modal::Quick { .. })));
    assert!(app.popup.is_none());
    assert_eq!(app.notice.as_deref(), Some("config.toml: invalid"));
}

/// #319: when the daemon goes away, nothing it showed stays as if live: the request
/// box closes, no agent runs, Chef shows as stopped, and the notice says how to start
/// it again. A reconnect reads everything anew.
#[test]
fn a_lost_daemon_takes_its_live_state_with_it() {
    let mut app = with_agents();
    app.update(Msg::Chef(Box::new(openchef_api::ChefWire {
        state: "thinking".into(),
        agent: Some("opus".into()),
        ..openchef_api::ChefWire::default()
    })));
    app.update(Msg::Approvals(vec![request(7, "command", "npm test", &[])]));
    assert!(app.modal.is_some() && !app.agents().is_empty());

    app.update(Msg::Disconnected("the daemon is not running".into()));
    assert!(app.modal.is_none(), "the box closes");
    assert!(app.approvals.is_empty() && app.agents().is_empty());
    let shown = screen(&app, 120, 24);
    assert!(
        shown.contains("◉ Chef stopped") && !shown.contains("agents ·"),
        "{shown}"
    );
    assert_eq!(
        app.notice.as_deref(),
        Some("The OpenChef service is not running · Start it")
    );
    let cmds = app.update(Msg::Connected);
    assert!(cmds.contains(&Cmd::Chef) && cmds.contains(&Cmd::RefreshApprovals));
    assert!(
        cmds.contains(&Cmd::Away),
        "away is read with Chef's state (D-079)"
    );
}

/// D-089: Chef's own request opens its box wherever the user is, since Chef waits for
/// it: from another conversation (a new TUI in the home folder) the box names the
/// conversation and project it belongs to; in its own, "this conversation".
#[test]
fn chefs_own_request_opens_in_any_conversation() {
    let mut app = connected();
    let mut own = request(8, "command", "cargo publish", &[]);
    own.task_id = None;
    own.conversation = Some(4);
    own.agent = "Chef".into();
    own.about = Some("release the crate (/work/shop)".into());
    app.chat.id = Some(3);
    app.update(Msg::Approvals(vec![own.clone()]));
    assert!(
        app.modal.is_some(),
        "another conversation: the box opens too"
    );
    let shown = screen(&app, 120, 30);
    assert!(
        shown.contains("Chef · release the crate (/work/shop)") && shown.contains("cargo publish"),
        "{shown}"
    );
    let mut app = connected();
    app.chat.id = Some(4);
    app.update(Msg::Approvals(vec![own]));
    let shown = screen(&app, 120, 30);
    assert!(shown.contains("Chef · this conversation"), "{shown}");
}

/// D-046: a request Chef decides first does not open a box; once Chef hands it over
/// (no longer Chef's), it does.
#[test]
fn chef_requests_do_not_open_a_box() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    app.now = Some(t0);
    let mut chefs = request(7, "command", "cargo test", &[]);
    chefs.chef = true;
    app.update(Msg::Approvals(vec![chefs.clone()]));
    app.now = Some(t0 + time::Duration::seconds(5));
    app.update(Msg::Tick);
    assert!(app.modal.is_none(), "Chef's to decide first");
    // D-057: nothing calls the user while Chef decides; the footer says Chef is on it.
    let shown = screen(&app, 120, 24);
    assert!(!shown.contains("waiting"), "{shown}");
    assert!(shown.contains("Chef deciding 1"), "{shown}");
    chefs.chef = false;
    app.update(Msg::Approvals(vec![chefs]));
    app.update(Msg::Tick);
    assert!(app.modal.is_some(), "handed to the user");
}

/// While text stands in the input no box opens (D-047), so the count is all that says
/// Chef waits: what Chef's own state adds to the line does not push it off the screen.
#[test]
fn the_waiting_count_stays_on_a_full_status_line() {
    let mut app = connected();
    app.update(Msg::Chef(Box::new(openchef_api::ChefWire {
        state: "thinking".into(),
        model: Some("claude-sonnet".into()),
        effort: Some("medium".into()),
        economy: Some("cheaper model".into()),
        ..openchef_api::ChefWire::default()
    })));
    app.update(key(KeyCode::Char('x')));
    let request = request(8, "command", "npm ci", &[]);
    app.update(Msg::Approvals(vec![request]));
    let shown = screen(&app, 80, 24);
    let status = shown.lines().last().unwrap();
    assert!(status.contains("⚠ 1 waiting · /approvals"), "{shown}");
}

/// A message typed while a plan's box is open puts the box aside only for that message:
/// it opens again once the input is empty. In a live run the task waited 21 minutes for a
/// box nobody saw. After `esc` the box stays away and the status line names it.
#[test]
fn a_plan_put_aside_is_not_forgotten() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    let at = |app: &mut App, s: i64| app.now = Some(t0 + time::Duration::seconds(s));
    at(&mut app, 0);
    let mut waiting = detail(A);
    waiting.task.status = "awaiting_approval".into();
    app.update(Msg::Tasks(vec![waiting.task.clone()]));
    at(&mut app, 5);
    app.update(Msg::Tick);
    assert!(
        matches!(app.modal, Some(openchef_tui::Modal::Plan { .. })),
        "opens itself"
    );

    at(&mut app, 10);
    for c in "one more wish".chars() {
        app.update(key(KeyCode::Char(c)));
    }
    assert!(app.modal.is_none(), "stepped aside");
    assert_eq!(app.input.text(), "one more wish");
    app.update(Msg::Tick);
    assert!(app.modal.is_none(), "not over a text being written");
    app.update(key(KeyCode::Enter));
    at(&mut app, 15);
    app.update(Msg::Tick);
    assert!(
        matches!(app.modal, Some(openchef_tui::Modal::Plan { .. })),
        "came back"
    );

    at(&mut app, 20);
    app.update(key(KeyCode::Esc));
    at(&mut app, 25);
    app.update(Msg::Tick);
    assert!(app.modal.is_none(), "esc keeps it away");
    let shown = screen(&app, 80, 24);
    let status = shown.lines().last().unwrap();
    assert!(status.contains("⚠ 1 plan waiting · /plan"), "{shown}");
    typed(&mut app, "/approvals");
    assert!(
        matches!(app.modal, Some(openchef_tui::Modal::Plan { .. })),
        "/approvals finds it"
    );
}

/// #107 item 1: with one request Chef decides and one for the user, every count the
/// user sees (footer, task list, the notice when the box steps aside) is 1.
#[test]
fn waiting_counts_only_the_users_requests() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    app.now = Some(t0);
    let mut chefs = request(7, "command", "cargo test", &[]);
    chefs.chef = true;
    let users = request(8, "command", "npm ci", &[]);
    app.update(Msg::Approvals(vec![chefs, users]));
    app.now = Some(t0 + time::Duration::seconds(5));
    app.update(Msg::Tick);
    let shown = screen(&app, 120, 24);
    assert_eq!(shown.matches("⚠ 1 waiting").count(), 2, "{shown}");
    assert!(shown.contains("Chef deciding 1"), "{shown}");
    assert!(app.modal.is_some(), "the user's request opens its box");
    // A letter steps the box aside (D-047) and leaves a notice with the count.
    app.now = Some(t0 + time::Duration::seconds(7));
    app.update(key(KeyCode::Char('x')));
    assert!(app.modal.is_none(), "stepped aside");
    assert_eq!(
        app.notice.as_deref(),
        Some("1 waiting · /approvals to open"),
        "Chef's request is not the user's to open"
    );
}

/// D-068: in a sandboxed task the user may decide a request Chef is still deciding:
/// its box opens, says so, and decides as usual.
#[test]
fn a_sandboxed_tasks_request_opens_while_chef_decides() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    app.now = Some(t0);
    let mut sandboxed = task(A, "running", "2026-11-30T08:00:00Z", "add rate limiting");
    sandboxed.sandbox = true;
    app.update(Msg::Tasks(vec![sandboxed]));
    let mut chefs = request(7, "command", "cargo test", &[]);
    chefs.chef = true;
    app.update(Msg::Approvals(vec![chefs]));
    app.now = Some(t0 + time::Duration::seconds(5));
    app.update(Msg::Tick);
    assert!(app.modal.is_some(), "the user may decide first");
    let shown = screen(&app, 120, 24);
    assert!(shown.contains("Chef is deciding"), "{shown}");
    app.now = Some(t0 + time::Duration::seconds(7));
    assert_eq!(
        app.update(key(KeyCode::Char('1'))),
        [decide(7, openchef_api::Verdict::Allow, None)]
    );
}

/// D-068: what Chef allowed on the host waits in a timed box with Chef's reason: "Let
/// it run" runs it now, "Stop" and esc overrule Chef; the box goes with the request.
#[test]
fn chef_allowed_waits_in_a_timed_box() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    app.now = Some(t0);
    let held = |id: i64| {
        let mut r = request(id, "command", "cargo test", &[]);
        r.chef = true;
        r.answer = Some("Chef: tests are routine".into());
        r.held_until = Some(t0 + time::Duration::seconds(3));
        r
    };
    let open = |app: &mut App, id: i64| {
        app.now = Some(t0);
        app.update(Msg::Approvals(vec![held(id)]));
        app.now = Some(t0 + time::Duration::milliseconds(1_200));
        app.update(Msg::Tick);
        assert!(app.modal.is_some(), "held for the user");
        app.now = Some(t0 + time::Duration::milliseconds(2_400));
    };
    open(&mut app, 7);
    insta::assert_snapshot!("held_box", screen(&app, 100, 20));
    assert_eq!(
        app.update(key(KeyCode::Char('2'))),
        [decide(7, openchef_api::Verdict::Deny, None)]
    );
    open(&mut app, 8);
    assert_eq!(
        app.update(key(KeyCode::Esc)),
        [decide(8, openchef_api::Verdict::Deny, None)],
        "esc stops it, as it is No elsewhere"
    );
    open(&mut app, 9);
    assert_eq!(
        app.update(key(KeyCode::Char('1'))),
        [decide(9, openchef_api::Verdict::Allow, None)]
    );
    app.update(Msg::Approvals(Vec::new()));
    assert!(app.modal.is_none(), "ran: the box is gone");
}

/// D-136: while the user is away no box opens by itself; `/approvals` still shows what
/// waits, and the box comes once they are back.
#[test]
fn no_box_opens_while_the_user_is_away() {
    let mut app = connected();
    let away = |on| openchef_api::AwayWire { on, sandbox: true };
    app.update(Msg::Away(away(true)));
    app.update(Msg::Approvals(vec![request(
        7,
        "command",
        "cargo test",
        &[],
    )]));
    app.update(Msg::Tick);
    assert!(app.modal.is_none());
    typed(&mut app, "/approvals");
    assert!(matches!(
        app.modal,
        Some(openchef_tui::Modal::Approvals { index: 0, .. })
    ));
    let mut app = connected();
    app.update(Msg::Away(away(true)));
    app.update(Msg::Approvals(vec![request(
        7,
        "command",
        "cargo test",
        &[],
    )]));
    app.update(Msg::Away(away(false)));
    app.update(Msg::Tick);
    assert!(app.modal.is_some(), "back: the request asks");
}

/// R6.3 + D-047: a waiting request opens its box by itself only on an empty input left
/// alone for a moment; its first keys are dropped; a letter steps it aside into the
/// input; only its digits decide. A question takes a number or typed text.
#[test]
fn requests_are_answered_in_their_box() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    let at = |app: &mut App, ms: i64| app.now = Some(t0 + time::Duration::milliseconds(ms));
    at(&mut app, 0);
    type_only(&mut app, "draft");
    app.update(Msg::Approvals(vec![
        request(7, "command", "cargo test", &[]),
        request(8, "question", "Which database?", &["sqlite", "postgres"]),
    ]));
    assert!(app.modal.is_none(), "a typed draft is never interrupted");
    app.update(ctrl('u'));
    at(&mut app, 500);
    app.update(Msg::Tick);
    assert!(app.modal.is_none(), "typed a moment ago");
    at(&mut app, 1_600);
    app.update(Msg::Tick);
    assert!(matches!(
        app.modal,
        Some(openchef_tui::Modal::Approvals { index: 0, .. })
    ));
    at(&mut app, 1_800);
    assert_eq!(
        app.update(key(KeyCode::Char('1'))),
        Vec::new(),
        "too soon: dropped"
    );
    at(&mut app, 2_500);
    assert_eq!(
        app.update(key(KeyCode::Char('y'))),
        Vec::new(),
        "no letter approves"
    );
    assert!(app.modal.is_none(), "the box stepped aside");
    assert_eq!(app.input.text(), "y", "and the letter was typed");
    app.update(ctrl('u'));
    at(&mut app, 5_000);
    app.update(Msg::Tick);
    assert!(
        app.modal.is_none(),
        "a dismissed request does not come back by itself"
    );
    typed(&mut app, "/approvals");
    assert!(matches!(
        app.modal,
        Some(openchef_tui::Modal::Approvals { index: 0, .. })
    ));
    assert_eq!(
        app.update(key(KeyCode::Char('1'))),
        [decide(7, openchef_api::Verdict::Allow, None)]
    );
    let mut allowed = request(7, "command", "cargo test", &[]);
    allowed.status = openchef_core::ApprovalStatus::Allowed;
    assert_eq!(
        app.update(Msg::Decided(Box::new(allowed))),
        [Cmd::RefreshApprovals]
    );
    assert_eq!(app.approvals.len(), 1);
    assert!(
        matches!(
            app.modal,
            Some(openchef_tui::Modal::Approvals { index: 0, .. })
        ),
        "the box moves on to the next request"
    );
    // #704: a second Enter or digit pressed at once was meant for the request that
    // left; the next one is read first.
    assert_eq!(app.update(key(KeyCode::Enter)), Vec::new(), "too soon");
    assert_eq!(app.update(key(KeyCode::Char('2'))), Vec::new(), "too soon");
    at(&mut app, 5_600);
    assert_eq!(
        app.update(key(KeyCode::Char('2'))),
        [decide(8, openchef_api::Verdict::Answer, Some("postgres"))]
    );
    for c in "mysql".chars() {
        app.update(key(KeyCode::Char(c)));
    }
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        [decide(8, openchef_api::Verdict::Answer, Some("mysql"))]
    );
    app.update(Msg::Approvals(Vec::new()));
    assert!(app.modal.is_none(), "nothing left to answer");
}

/// #206: when the shown request is settled elsewhere, the box shows the next one with
/// the default choice highlighted, and an Enter pressed just then is dropped: it was
/// meant for the request the user read.
#[test]
fn a_request_settled_elsewhere_resets_the_box() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    let at = |app: &mut App, ms: i64| app.now = Some(t0 + time::Duration::milliseconds(ms));
    at(&mut app, 0);
    app.update(Msg::Approvals(vec![
        request(7, "command", "cargo test", &[]),
        request(8, "command", "rm -rf target", &[]),
    ]));
    at(&mut app, 1_000);
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    assert!(matches!(
        app.modal,
        Some(openchef_tui::Modal::Approvals {
            index: 0,
            choice: 2,
            ..
        })
    ));
    at(&mut app, 2_000);
    app.update(Msg::Approvals(vec![request(
        8,
        "command",
        "rm -rf target",
        &[],
    )]));
    assert!(
        matches!(
            app.modal,
            Some(openchef_tui::Modal::Approvals {
                index: 0,
                choice: 0,
                ..
            })
        ),
        "{:?}",
        app.modal
    );
    at(&mut app, 2_100);
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        Vec::new(),
        "too soon: dropped"
    );
    at(&mut app, 2_600);
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        [decide(8, openchef_api::Verdict::Allow, None)]
    );
}

#[test]
fn request_box() {
    let mut app = connected();
    app.update(Msg::Approvals(vec![request(
        8,
        "question",
        "Which database?",
        &["sqlite", "postgres"],
    )]));
    assert!(app.modal.is_some(), "an idle, empty input lets it open");
    app.update(key(KeyCode::Char('m')));
    insta::assert_snapshot!(screen(&app, 100, 20));
}

/// A command longer than the screen is wrapped in its box, never cut: the user sees
/// all of what they allow (found in a real terminal).
#[test]
fn a_long_command_is_wrapped_in_its_box() {
    let mut app = connected();
    let tail = "ends-here-visibly";
    let long = format!(
        "printf 'hi' > {}/hello.txt && cat {tail}",
        "/very/long/path".repeat(8)
    );
    app.update(Msg::Approvals(vec![request(9, "command", &long, &[])]));
    let shown = screen(&app, 80, 24);
    assert!(
        shown.contains(tail),
        "the end of the command shows:\n{shown}"
    );
}

/// A request taller than the terminal keeps its question and answers in view; what it
/// asks for scrolls with pgup pgdn, and the title says so (#370).
#[test]
fn a_request_taller_than_the_screen_scrolls_and_keeps_its_answers() {
    let mut app = connected();
    let script: Vec<String> = (1..=40).map(|i| format!("print('line {i:02}')")).collect();
    let summary = format!("python3 - <<'EOF'\n{}\nEOF", script.join("\n"));
    app.update(Msg::Approvals(vec![request(9, "command", &summary, &[])]));
    let first = screen(&app, 100, 24);
    for always in ["Do you want to proceed?", "1. Yes", "2. No"] {
        assert!(first.contains(always), "{always} shows:\n{first}");
    }
    assert!(first.contains("python3 - <<'EOF'"), "{first}");
    assert!(!first.contains("line 40"), "{first}");
    assert!(
        first.contains("pgup pgdn 1–"),
        "the title says it scrolls:\n{first}"
    );

    app.update(key(KeyCode::End));
    let last = screen(&app, 100, 24);
    assert!(
        last.contains("line 40") && last.contains("│   EOF "),
        "{last}"
    );
    assert!(last.contains("1. Yes"), "{last}");
    assert!(last.contains(" of 42 "), "{last}");

    for _ in 0..6 {
        app.update(key(KeyCode::PageUp));
    }
    assert_eq!(screen(&app, 100, 24), first, "pgup goes back to the top");
    app.update(key(KeyCode::PageDown));
    let next = screen(&app, 100, 24);
    assert!(
        next.contains("pgup pgdn 9–16 of 42") && !next.contains("line 01"),
        "pgdn moves on by the rows shown:\n{next}"
    );
    // ↑↓ still choose an answer, the box does not scroll away from it.
    app.update(key(KeyCode::Down));
    assert!(screen(&app, 100, 24).contains("❯ 2."));
}

/// #395: on a narrow terminal the mode line ends in `…` where it is cut, and a request
/// answer that wraps goes on under its text, not under its number.
#[test]
fn narrow_cuts_end_in_an_ellipsis_and_answers_wrap_under_their_text() {
    let mut app = connected();
    app.options.permissions = Some("acceptEdits".into());
    let s = screen(&app, 40, 20);
    let mode = s.lines().find(|l| l.contains("accept edits ▾")).unwrap();
    assert!(mode.trim_end().ends_with('…'), "{mode:?}");

    app.update(Msg::Approvals(vec![request(9, "command", "ls", &[])]));
    let s = screen(&app, 44, 20);
    let rows: Vec<&str> = s.lines().collect();
    let at = rows
        .iter()
        .position(|l| l.contains("2. No, and tell opus"))
        .unwrap_or_else(|| panic!("{s}"));
    let next = rows[at + 1];
    assert!(
        next.starts_with("│      ") && !next.contains("3."),
        "the answer goes on under its text:\n{s}"
    );
}

/// #393: pgdn and pgup step by the rows the command gets, so on a small screen no row
/// is skipped between the first page and the last.
#[test]
fn a_request_box_pages_by_the_rows_it_shows() {
    let mut app = connected();
    app.rows = 20;
    let script: Vec<String> = (1..=12).map(|i| format!("print('line {i:02}')")).collect();
    let summary = format!("python3 - <<'EOF'\n{}\nEOF", script.join("\n"));
    app.update(Msg::Approvals(vec![request(9, "command", &summary, &[])]));
    let title = |app: &App| {
        let s = screen(app, 56, 20);
        s.lines()
            .find(|l| l.contains("pgup pgdn"))
            .unwrap_or_else(|| panic!("{s}"))
            .to_owned()
    };
    let first = title(&app);
    let (shown, total) = first
        .split("pgup pgdn 1–")
        .nth(1)
        .and_then(|r| r.split(' ').next().zip(r.split(" of ").nth(1)))
        .unwrap();
    let shown: usize = shown.parse().unwrap();
    let total: usize = total.split(' ').next().unwrap().parse().unwrap();
    assert!(shown < total, "{first}");
    // Every row comes into view, one page after another.
    let mut seen = shown;
    while seen < total {
        app.update(key(KeyCode::PageDown));
        let next = title(&app);
        let from: usize = next
            .split("pgup pgdn ")
            .nth(1)
            .and_then(|r| r.split('–').next())
            .unwrap()
            .parse()
            .unwrap();
        assert!(from <= seen + 1, "a row was skipped: {next}");
        seen = from - 1 + shown;
    }
    app.update(key(KeyCode::PageUp));
    assert!(
        !title(&app).contains(&format!("{total} of {total}")),
        "pgup steps back"
    );
}

/// `/away`, `/away nosandbox` and `/away off` set the switch; the answer shows in the
/// status bar and, while on, an AWAY badge in the top bar (D-079, #379).
#[test]
fn away_sets_the_switch_and_shows_a_badge() {
    use openchef_api::AwayWire;
    let mut app = connected();
    let sent = |app: &mut App, line: &str| {
        let mut cmds = Vec::new();
        for c in line.chars() {
            cmds.extend(app.update(key(KeyCode::Char(c))));
        }
        cmds.extend(app.update(key(KeyCode::Enter)));
        cmds
    };
    let on = AwayWire {
        on: true,
        sandbox: true,
    };
    assert!(sent(&mut app, "/away").contains(&Cmd::SetAway(on)));
    // As on the command line: `openchef away on`, with `--no-sandbox`.
    assert!(sent(&mut app, "/away on").contains(&Cmd::SetAway(on)));
    assert!(
        sent(&mut app, "/away nosandbox").contains(&Cmd::SetAway(AwayWire {
            on: true,
            sandbox: false
        }))
    );
    let off = AwayWire {
        on: false,
        sandbox: false,
    };
    assert!(sent(&mut app, "/away off").contains(&Cmd::SetAway(off)));
    assert!(!screen(&app, 100, 24).contains("AWAY"));

    app.update(Msg::AwaySet(on));
    let shown = screen(&app, 100, 24);
    assert!(shown.lines().next().unwrap().contains(" AWAY "), "{shown}");
    assert!(
        shown.contains("Away on: nothing asks you, Chef decides"),
        "{shown}"
    );
    app.update(Msg::Away(off));
    assert!(!screen(&app, 100, 24).contains("AWAY"));

    sent(&mut app, "/away later");
    assert!(screen(&app, 100, 24).contains("/away takes on, off or nosandbox"));
}

/// The first message to Chef while away asks whether to turn it off and never turns it
/// off by itself; "No" keeps it and later messages do not ask again, until away is
/// turned on anew. "Yes" turns it off (D-079, #379).
#[test]
fn a_message_while_away_asks_to_turn_it_off() {
    use openchef_api::AwayWire;
    let on = AwayWire {
        on: true,
        sandbox: true,
    };
    let off = AwayWire {
        on: false,
        sandbox: false,
    };
    let mut app = connected();
    app.update(Msg::Away(on));
    typed(&mut app, "how is it going?");
    assert!(app.chat.sending, "the message is sent anyway");
    let shown = screen(&app, 100, 24);
    assert!(shown.contains("You are away. Turn it off?"), "{shown}");
    assert!(shown.contains("❯ 2. No"), "it starts on No: {shown}");
    assert!(
        app.update(key(KeyCode::Char('2'))).is_empty(),
        "No keeps it"
    );
    assert!(app.modal.is_none());
    assert!(app.away.is_some_and(|w| w.on));

    typed(&mut app, "and now?");
    assert!(app.modal.is_none(), "asked once");

    app.update(Msg::Away(off));
    app.update(Msg::Away(on));
    typed(&mut app, "back");
    assert!(app.modal.is_some(), "on anew, it asks again");
    assert_eq!(
        app.update(key(KeyCode::Char('1'))),
        [Cmd::SetAway(off)],
        "Yes turns it off"
    );

    app.update(Msg::Away(off));
    app.update(Msg::Away(on));
    typed(&mut app, "I am back");
    assert!(app.modal.is_some());
    app.update(Msg::Away(off));
    assert!(app.modal.is_none(), "Chef turned it off: nothing to ask");
}

/// #704: whoever just turned away on and goes on writing has not come back: the box comes
/// with the first message after a quiet time. A TUI opened while away asks at once.
#[test]
fn away_turned_on_a_moment_ago_is_not_questioned() {
    use openchef_api::AwayWire;
    let set = |on| Msg::Away(AwayWire { on, sandbox: false });
    let at = |app: &mut App, minute: u8| {
        app.now = Some(
            time::macros::datetime!(2026-12-28 10:00 UTC)
                .replace_minute(minute)
                .unwrap(),
        );
    };
    let mut app = connected();
    app.update(set(false));
    at(&mut app, 0);
    app.update(set(true));
    for minute in [1, 5, 9] {
        at(&mut app, minute);
        typed(&mut app, "one more thing");
        assert!(app.modal.is_none(), "still here at {minute}");
    }
    at(&mut app, 20);
    typed(&mut app, "how did it go?");
    assert!(app.modal.is_some(), "back after a quiet time");

    let mut opened = connected();
    at(&mut opened, 0);
    opened.update(set(true));
    typed(&mut opened, "I am back");
    assert!(opened.modal.is_some(), "away was on before this TUI");
}

/// A finished task the user started stays in view with its events, instead of an
/// empty "no agent is running" (found in a real terminal).
#[test]
fn a_finished_task_stays_in_view() {
    let mut app = connected();
    app.update(Msg::Tasks(vec![task(
        A,
        "done",
        "2026-11-30T10:00:00Z",
        "create hello.txt",
    )]));
    let mut transcript = openchef_tui::transcript::Transcript::default();
    transcript.note("created hello.txt and committed it");
    app.opened = Some(openchef_tui::Opened {
        id: A.into(),
        detail: None,
        transcript,
        back: 0,
        debate: false,
        report: None,
        decisions: false,
    });
    let shown = screen(&app, 120, 24);
    assert!(shown.contains("created hello.txt"), "{shown}");
    assert!(!shown.contains("no agent is running"), "{shown}");
}

fn plan_result(id: &str) -> openchef_api::PlanResult {
    serde_json::from_value(json!({
        "task": serde_json::to_value(task(id, "awaiting_approval", "2026-11-30T10:00:00Z", "add rate limiting")).unwrap(),
        "plan": {"title": "Rate limiting", "steps": [
            {"title": "middleware", "prompt": "p", "files": ["src/limit.rs"], "verify": "cargo test",
             "size": "small", "importance": "high", "reason": "the core of it"}]},
        "findings": [{"step": 0, "round": 2, "id": "gpt/F1", "severity": "major",
            "claim": "no burst limit", "evidence": "e", "fix": "f", "status": "open"}]
    }))
    .unwrap()
}

/// R6.3 + D-047, #421: a plan awaiting approval opens its box by itself, with choices
/// as Claude Code's: ↑↓ move `❯`, enter chooses, digits are shortcuts. 1 approves, 2
/// edits in the editor (an edited document is stored, anything else is refused), 3
/// opens a field whose text goes to Chef. `/plan` reopens it.
#[test]
fn a_plan_is_approved_edited_or_sent_back_to_chef_in_its_box() {
    let mut app = connected();
    app.update(key(KeyCode::Enter));
    assert_eq!(typed(&mut app, "/plan"), Vec::new());
    assert!(
        app.notice
            .as_deref()
            .unwrap()
            .contains("no plan is waiting")
    );
    let mut d = detail(A);
    d.task.status = "awaiting_approval".into();
    assert_eq!(
        app.update(Msg::Detail(Box::new(d))),
        [Cmd::GetPlan(A.into())],
        "the box opens by itself"
    );
    assert_eq!(
        app.update(key(KeyCode::Char('1'))),
        Vec::new(),
        "not before it is read"
    );
    app.update(Msg::Plan(Box::new(plan_result(A))));
    let shown = screen(&app, 100, 30);
    for line in [
        "Would you like to proceed?",
        "❯ 1. Yes, start the work",
        "  2. Edit the plan in your editor",
        "  3. No, tell Chef what to change",
    ] {
        assert!(shown.contains(line), "{line}:\n{shown}");
    }

    // 2: the editor, by digit or by ↓ enter.
    let cmds = app.update(key(KeyCode::Char('2')));
    let [Cmd::EditPlan { id, text }] = cmds.as_slice() else {
        panic!("{cmds:?}");
    };
    assert_eq!(id, A);
    assert!(text.contains("\"middleware\""));
    let saved = app.update(Msg::Edited {
        id: A.into(),
        result: Ok(text.replace("middleware", "limiter")),
    });
    assert!(
        matches!(saved.as_slice(), [Cmd::SavePlan(p)] if p.plan.steps[0].title == "limiter"),
        "{saved:?}"
    );
    assert_eq!(
        app.update(Msg::Edited {
            id: A.into(),
            result: Ok("not json".into())
        }),
        Vec::new()
    );
    assert!(
        app.notice
            .as_deref()
            .unwrap()
            .contains("not a plan document")
    );
    assert!(
        screen(&app, 100, 30).contains("❯ 2. Edit the plan"),
        "2 stays on it"
    );
    app.update(key(KeyCode::Up));
    assert!(screen(&app, 100, 30).contains("❯ 1. Yes"));
    app.update(key(KeyCode::Down));
    assert!(screen(&app, 100, 30).contains("❯ 2. Edit the plan"));
    assert!(
        matches!(
            app.update(key(KeyCode::Enter)).as_slice(),
            [Cmd::EditPlan { .. }]
        ),
        "enter chooses the highlighted one"
    );

    // 1 approves; esc keeps it for later; /plan reopens.
    typed(&mut app, "/plan");
    app.update(Msg::Plan(Box::new(plan_result(A))));
    app.update(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(app.notice.as_deref().unwrap().contains("/plan"));
    assert!(
        app.update(Msg::Tick)
            .iter()
            .all(|c| !matches!(c, Cmd::GetPlan(_))),
        "dismissed"
    );
    typed(&mut app, "/plan");
    app.update(Msg::Plan(Box::new(plan_result(A))));
    assert_eq!(
        app.update(key(KeyCode::Char('1'))),
        [Cmd::ApprovePlan(A.into())]
    );
    assert!(app.modal.is_none());
}

/// #421: the plan box's third choice opens a field; empty, enter goes back to the
/// choices; with text, it goes to Chef with the plan's task, and the box waits.
#[test]
fn a_plan_note_goes_to_chef() {
    let mut app = connected();
    typed(&mut app, "/plan");
    app.modal = Some(openchef_tui::app::Modal::Plan {
        id: A.into(),
        plan: Some(Box::new(plan_result(A))),
        scroll: 0,
        choice: 0,
        note: openchef_tui::input::Line::default(),
    });
    assert_eq!(app.update(key(KeyCode::Char('3'))), Vec::new());
    assert!(screen(&app, 100, 30).contains("❯ 3. No, tell Chef what to change"));
    assert_eq!(app.update(key(KeyCode::Enter)), Vec::new());
    assert!(
        screen(&app, 100, 30).contains("❯ 1. Yes"),
        "back to the choices"
    );
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    for c in "split it in two".chars() {
        app.update(key(KeyCode::Char(c)));
    }
    assert!(screen(&app, 100, 30).contains("› split it in two"));
    let cmds = app.update(key(KeyCode::Enter));
    let [Cmd::ChatSend { text, .. }] = cmds.as_slice() else {
        panic!("{cmds:?}");
    };
    assert!(
        text.contains(A) && text.ends_with("split it in two"),
        "Chef learns which plan: {text}"
    );
    assert!(app.modal.is_none(), "the box waits for Chef's change");
    assert!(app.input.text().is_empty(), "nothing leaked to the input");

    // Chef's answer opens the box again, with the plan as it is now.
    app.update(Msg::Tasks(vec![task(
        A,
        "awaiting_approval",
        "2026-11-30T10:00:00Z",
        "add rate limiting",
    )]));
    assert!(app.modal.is_none(), "not before Chef answers");
    app.update(Msg::ChatMessage(Box::new(
        serde_json::from_value(json!({
            "id": 2, "conversation": 1, "role": "chef",
            "text": "Done, two steps now.", "tasks": [A], "at": "2026-11-30T10:00:00Z"
        }))
        .unwrap(),
    )));
    let cmds = app.update(Msg::Tick);
    assert!(cmds.contains(&Cmd::GetPlan(A.into())), "{cmds:?}");
}

/// #446: a note on a plan goes to the conversation Chef started its task from, not to
/// the one open here; a task without one keeps the open conversation.
#[test]
fn a_plan_note_goes_to_the_plans_conversation() {
    let note = |conversation: Option<i64>| {
        let mut app = connected();
        app.chat.id = Some(9);
        let mut t = task(
            A,
            "awaiting_approval",
            "2026-11-30T10:00:00Z",
            "add rate limiting",
        );
        t.conversation = conversation;
        app.update(Msg::Tasks(vec![t]));
        app.modal = Some(openchef_tui::app::Modal::Plan {
            id: A.into(),
            plan: Some(Box::new(plan_result(A))),
            scroll: 0,
            choice: 2,
            note: openchef_tui::input::Line::default(),
        });
        for c in "split it".chars() {
            app.update(key(KeyCode::Char(c)));
        }
        let cmds = app.update(key(KeyCode::Enter));
        let [Cmd::ChatSend { conversation, .. }] = cmds.as_slice() else {
            panic!("{cmds:?}");
        };
        *conversation
    };
    assert_eq!(note(Some(4)), Some(4), "the plan's own conversation");
    assert_eq!(note(None), Some(9), "the open one when the task names none");
}

/// Found live: a plan of another project opened over this one and did not say so.
#[test]
fn a_box_of_another_project_names_it() {
    let mut app = connected();
    app.cwd = "/r/sub".into();
    app.tasks = vec![task(
        A,
        "awaiting_approval",
        "2026-12-20T10:00:00Z",
        "plan it",
    )];
    app.modal = Some(openchef_tui::app::Modal::Plan {
        id: A.into(),
        plan: Some(Box::new(plan_result(A))),
        scroll: 0,
        choice: 0,
        note: openchef_tui::input::Line::default(),
    });
    assert!(!screen(&app, 100, 30).contains("another project"));
    app.cwd = "/mine".into();
    assert!(screen(&app, 100, 30).contains("For another project: /r"));
    app.modal = None;
    app.update(Msg::Approvals(vec![request(7, "command", "npm test", &[])]));
    let asked = screen(&app, 100, 30);
    assert!(
        asked.contains("npm test") && asked.contains("For another project: /r"),
        "{asked}"
    );
}

/// #462: the box Chef's first answer reopened shows the plan Chef edits after it.
#[test]
fn an_open_plan_box_reads_an_edited_plan_again() {
    let mut app = connected();
    app.modal = Some(openchef_tui::app::Modal::Plan {
        id: A.into(),
        plan: Some(Box::new(plan_result(A))),
        scroll: 0,
        choice: 0,
        note: openchef_tui::input::Line::default(),
    });
    let cmds = app.update(Msg::Event(Box::new(notice(
        A,
        "plan edited by Chef: 1 steps",
    ))));
    assert!(cmds.contains(&Cmd::GetPlan(A.into())), "{cmds:?}");
    let cmds = app.update(Msg::Event(Box::new(notice(
        B,
        "plan edited by Chef: 1 steps",
    ))));
    assert!(
        !cmds.contains(&Cmd::GetPlan(B.into())),
        "no box for B: {cmds:?}"
    );
}

/// #421: a plan taller than the screen scrolls with pgup pgdn; its choices never get
/// cut.
#[test]
fn a_long_plan_scrolls_and_keeps_its_choices() {
    let mut app = connected();
    let mut p = plan_result(A);
    let step = p.plan.steps[0].clone();
    p.plan.steps = (1..=20)
        .map(|i| {
            let mut s = step.clone();
            s.title = format!("step number {i:02}");
            s
        })
        .collect();
    typed(&mut app, "/plan");
    app.modal = Some(openchef_tui::app::Modal::Plan {
        id: A.into(),
        plan: Some(Box::new(p)),
        scroll: 0,
        choice: 0,
        note: openchef_tui::input::Line::default(),
    });
    let first = screen(&app, 56, 20);
    assert!(first.contains("step number 01"), "{first}");
    assert!(first.contains("3. No, tell Chef"), "{first}");
    assert!(first.contains("pgup pgdn"), "{first}");
    app.update(key(KeyCode::End));
    let last = screen(&app, 56, 20);
    assert!(last.contains("no burst limit"), "{last}");
    assert!(last.contains("1. Yes, start the work"), "{last}");
    app.update(key(KeyCode::Home));
    assert_eq!(screen(&app, 56, 20), first);
}

#[test]
fn plan_box() {
    let mut app = connected();
    app.update(key(KeyCode::Enter));
    let mut d = detail(A);
    d.task.status = "awaiting_approval".into();
    app.update(Msg::Detail(Box::new(d)));
    app.update(Msg::Plan(Box::new(plan_result(A))));
    insta::assert_snapshot!(screen(&app, 100, 24));
}

/// A task whose debate went through every phase.
fn debated() -> TaskDetail {
    let mut d = detail(A);
    let attempts = json!([
        {"id": 2, "step": 0, "role": "council", "agent": "gpt", "pool": "chatgpt-plus", "status": "succeeded", "startedAt": "2026-11-30T10:00:00Z"},
        {"id": 4, "step": 1, "role": "review", "agent": "gpt", "pool": "chatgpt-plus", "status": "succeeded", "startedAt": "2026-11-30T10:00:00Z"},
        {"id": 5, "step": 1, "role": "review", "agent": "gem", "pool": "gemini", "status": "succeeded", "startedAt": "2026-11-30T10:00:00Z"},
        {"id": 9, "step": 0, "role": "audit", "agent": "gem", "pool": "gemini", "status": "succeeded", "startedAt": "2026-11-30T10:00:00Z"}
    ]);
    d.attempts = serde_json::from_value(attempts).unwrap();
    let f = |step: u32,
             phase: &str,
             round: u32,
             attempt: Option<i64>,
             id: &str,
             sev: &str,
             status: &str,
             note: Option<&str>| {
        json!({"step": step, "phase": phase, "round": round, "attempt": attempt, "id": id,
            "severity": sev, "file": "src/limit.rs", "line": 12, "claim": format!("{id} is wrong"),
            "evidence": "e", "fix": "f", "status": status, "note": note})
    };
    d.findings = serde_json::from_value(json!([
        f(0, "council", 1, Some(2), "gpt/F1", "major", "fixed", None),
        f(1, "review", 1, Some(4), "F1", "blocker", "fixed", None),
        f(
            1,
            "review",
            1,
            Some(4),
            "F2",
            "major",
            "disputed",
            Some("the test covers it")
        ),
        f(
            1,
            "review",
            2,
            Some(5),
            "F3",
            "major",
            "dismissed",
            Some("arbiter: not a defect")
        ),
        f(0, "audit", 1, None, "V1", "blocker", "open", None),
        f(0, "audit", 1, Some(9), "F1", "nit", "nit", None)
    ]))
    .unwrap();
    d
}

/// R6.4: `d` switches the task pane to the debate: phases, rounds, who raised each
/// finding and how it ended.
#[test]
fn debate_view() {
    let mut app = connected();
    app.update(key(KeyCode::Enter));
    app.update(Msg::Detail(Box::new(debated())));
    app.update(ctrl('o'));
    assert!(app.opened.as_ref().unwrap().debate);
    insta::assert_snapshot!(screen(&app, 120, 26));
    app.update(ctrl('o'));
    assert!(
        !app.opened.as_ref().unwrap().debate,
        "ctrl+o goes back to the events"
    );
}

/// R7.4 (§21.4): `/report` shows the opened task's report in the task pane, from its
/// top; `/report` again goes back to the events.
#[test]
fn report_view() {
    let mut app = connected();
    app.update(key(KeyCode::Enter));
    app.update(Msg::Detail(Box::new(debated())));
    assert_eq!(typed(&mut app, "/report"), [Cmd::Report(A.into())]);
    let report: openchef_api::Report = serde_json::from_str(include_str!(
        "../../openchef-api/tests/fixtures/report.json"
    ))
    .unwrap();
    let mut other = report.clone();
    other.task = B.parse().unwrap();
    app.update(Msg::Report(Box::new(other)));
    assert!(
        app.opened.as_ref().unwrap().report.is_none(),
        "another task's report is not shown"
    );
    app.update(Msg::Report(Box::new(report)));
    assert_eq!(app.focus, Focus::Task, "the arrows scroll it");
    insta::assert_snapshot!(screen(&app, 120, 26));
    let back = app.opened.as_ref().unwrap().back;
    app.update(Msg::Event(Box::new(notice(A, "live"))));
    assert_eq!(
        app.opened.as_ref().unwrap().back,
        back,
        "a live event does not move the report"
    );
    assert_eq!(typed(&mut app, "/report"), Vec::new());
    assert!(
        app.opened.as_ref().unwrap().report.is_none(),
        "/report again goes back to the events"
    );

    let mut none = connected();
    let cmds = typed(&mut none, "/report");
    assert_eq!(cmds.last(), Some(&Cmd::Report(A.into())), "{cmds:?}");
    assert_eq!(none.opened.as_ref().unwrap().id, A, "the newest task opens");
}

/// What the plan box answered is over once the task is.
#[test]
fn an_approved_plans_line_leaves_with_its_task() {
    let mut app = connected();
    app.update(Msg::Acted(format!("plan of {A} approved; its steps run")));
    let mut status = ev(A, EventKind::TaskStatus);
    status.status = Some("running".into());
    app.update(Msg::Event(Box::new(status.clone())));
    assert!(app.notice.is_some(), "still true");
    status.status = Some("done".into());
    app.update(Msg::Event(Box::new(status)));
    assert_eq!(app.notice, None);
}

/// R6.4: an edit in the stream shows its diff, cut to a few lines a side.
#[test]
fn edits_show_a_short_diff() {
    let mut t = openchef_tui::transcript::Transcript::default();
    let mut call = ev(A, EventKind::Agent);
    call.runtime = Some(openchef_runtime::Event {
        at: time::OffsetDateTime::UNIX_EPOCH,
        body: openchef_runtime::EventBody::ToolCall(openchef_runtime::ToolCall {
            id: String::new(),
            name: "Edit".into(),
            input: json!({"file_path": "src/a.rs", "old_string": "let x = 1;",
                "new_string": "let x = 2;\nlet y = 3;\na\nb\nc\nd"}),
            signature: String::new(),
        }),
    });
    assert_eq!(t.push(&call), 7);
    let text: Vec<String> = t.lines().iter().map(ToString::to_string).collect();
    assert_eq!(
        text,
        [
            "  ● Edit  src/a.rs",
            "    - let x = 1;",
            "    + let x = 2;",
            "    + let y = 3;",
            "    + a",
            "    + b",
            "    + … 2 more"
        ]
    );
}

/// R6.7a: three agents at work on task A (claude implements, codex reviews, agy plans),
/// each with a little output.
fn with_agents() -> App {
    let mut app = connected();
    let attempt = |id: i64, step: u32, role: &str, runtime: &str, model: &str| {
        json!({"id": id, "step": step, "role": role, "agent": runtime, "runtime": runtime,
               "model": model, "pool": runtime, "status": "running",
               "startedAt": format!("2026-11-30T10:0{id}:00Z")})
    };
    let mut d = serde_json::to_value(detail(A)).unwrap();
    d["attempts"] = json!([
        attempt(1, 2, "implement", "claude", "sonnet"),
        attempt(2, 1, "review", "codex", "gpt-5"),
        attempt(3, 0, "plan", "agy", "gemini"),
        {"id": 9, "step": 1, "role": "implement", "agent": "claude", "runtime": "claude",
         "pool": "claude", "status": "succeeded", "startedAt": "2026-11-30T09:00:00Z"}
    ]);
    app.update(Msg::Detail(Box::new(serde_json::from_value(d).unwrap())));
    let said = |attempt: i64, text: &str| {
        let mut e = ev(A, EventKind::Agent);
        e.attempt = Some(attempt);
        e.runtime = Some(openchef_runtime::Event {
            at: time::OffsetDateTime::UNIX_EPOCH,
            body: openchef_runtime::EventBody::Text(text.into()),
        });
        Msg::Event(Box::new(e))
    };
    app.update(said(1, "Moving the refund rule into the service.\n"));
    app.update(said(2, "Blocker: the migration adds a NOT NULL column.\n"));
    app.update(said(3, "Three steps: table, screen, check.\n"));
    app.update(key(KeyCode::Esc)); // to the input
    app.update(key(KeyCode::Tab)); // tab on an empty input: the agents
    app
}

#[test]
fn running_attempts_become_agents_with_their_own_streams() {
    let app = with_agents();
    let agents = app.agents();
    let labels: Vec<String> = agents
        .iter()
        .map(openchef_tui::agents::Agent::label)
        .collect();
    assert_eq!(
        labels,
        ["claude · sonnet", "codex · gpt-5", "agy · gemini"],
        "running attempts only, oldest first"
    );
    assert_eq!(agents[0].place(), format!("{A} › step 2/2 › implement"));
    assert_eq!(agents[2].place(), format!("{A} › plan › plan"));
    assert_eq!(agents[1].stream.unwrap().len(), 1);
    let mut app = app;
    let mut ended = serde_json::to_value(app.details[A].clone()).unwrap();
    ended["attempts"][1]["status"] = json!("succeeded");
    app.update(Msg::Detail(Box::new(
        serde_json::from_value(ended).unwrap(),
    )));
    assert_eq!(app.agents().len(), 2);
    assert!(
        !app.streams.contains_key(&2),
        "an ended attempt's stream is dropped"
    );
}

#[test]
fn agents_keys_move_zoom_and_switch_layouts() {
    let mut app = with_agents();
    assert_eq!(app.focus, Focus::Agents);
    app.update(key(KeyCode::Right));
    app.update(key(KeyCode::Right));
    app.update(key(KeyCode::Right));
    assert_eq!(app.cell, 2, "stops at the last agent");
    app.update(key(KeyCode::Enter));
    assert!(app.board && !app.zoom, "enter on the strip opens the board");
    app.update(key(KeyCode::Enter));
    assert!(app.zoom, "enter on the board opens the agent");
    app.update(key(KeyCode::Esc));
    assert!(!app.zoom && app.board);
    assert_eq!(app.focus, Focus::Agents, "esc left full screen first");
    app.update(key(KeyCode::Esc));
    assert!(!app.board, "then the board");
    assert_eq!(app.focus, Focus::Input, "straight back to the conversation");
    app.update(key(KeyCode::Tab));
    app.update(key(KeyCode::Char('x')));
    assert_eq!(
        (app.focus, app.input.text()),
        (Focus::Input, "x"),
        "a letter in the board is typed into the input"
    );
    app.update(ctrl('u'));
    app.update(ctrl('l'));
    assert_eq!(app.layout, openchef_config::Layout::Tabs);
    app.update(ctrl('l'));
    assert_eq!(app.layout, openchef_config::Layout::List);
    app.update(ctrl('l'));
    assert_eq!(app.layout, openchef_config::Layout::Grid);
    assert_eq!(app.notice.as_deref(), Some("layout: grid"));
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "layout tabs");
    assert_eq!(app.layout, openchef_config::Layout::Tabs);
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "layout split");
    assert_eq!(
        app.notice.as_deref(),
        Some("/layout must be one of grid, tabs, list")
    );
    assert!(app.side);
    app.update(ctrl('b'));
    assert!(!app.side, "ctrl+b hides the right column");
}

/// What each agent does now is on the main screen, and `↓` or `/view` opens the live
/// board, and one `esc` leaves it.
#[test]
fn the_running_agents_can_be_watched() {
    let mut app = with_agents();
    let id = app.agents()[0].attempt.id;
    let mut call = ev(A, EventKind::Agent);
    call.attempt = Some(id);
    call.runtime = Some(openchef_runtime::Event {
        at: time::OffsetDateTime::UNIX_EPOCH,
        body: openchef_runtime::EventBody::ToolCall(openchef_runtime::ToolCall {
            id: String::new(),
            name: "Edit".into(),
            input: json!({"file_path": "/h/worktrees/repo-1/x1/src/limit.rs"}),
            signature: String::new(),
        }),
    });
    app.update(Msg::Event(Box::new(call)));
    app.update(key(KeyCode::Esc));
    let shown = screen(&app, 140, 30);
    assert!(shown.contains("↓ view"), "{shown}");
    assert!(shown.contains("Edit  src/limit.rs"), "{shown}");
    app.update(key(KeyCode::Down));
    assert!(app.board && app.focus == Focus::Agents);
    assert!(!screen(&app, 140, 30).contains("↓ view"), "it is open");
    app.update(key(KeyCode::Esc));
    assert!(!app.board && app.focus == Focus::Input);
    typed(&mut app, "/view");
    assert!(app.board && app.focus == Focus::Agents);
    let cancel = typed(&mut app, "/cancel");
    assert_eq!(cancel, [Cmd::Cancel(A.into())], "the chosen agent's task");

    app.update(Msg::Tasks(vec![task(
        A,
        "done",
        "2026-11-30T08:00:00Z",
        "x",
    )]));
    assert_eq!(app.focus, Focus::Input, "nothing is left to watch");
    assert!(!app.board);

    let mut idle = App::default();
    typed(&mut idle, "/view");
    assert!(idle.notice.unwrap().contains("no agent works now"));
}

#[test]
fn agent_layouts() {
    let mut app = with_agents();
    app.cwd = "/work/repo".into();
    app.board = true;
    insta::assert_snapshot!("agents_grid", screen(&app, 140, 24));
    app.layout = openchef_config::Layout::Tabs;
    insta::assert_snapshot!("agents_tabs", screen(&app, 140, 24));
    app.layout = openchef_config::Layout::List;
    insta::assert_snapshot!("agents_list", screen(&app, 140, 24));
    app.layout = openchef_config::Layout::Grid;
    app.cell = 1;
    app.zoom = true;
    insta::assert_snapshot!("agents_zoomed", screen(&app, 140, 24));
}

#[test]
fn a_grid_that_does_not_fit_shows_tabs() {
    let mut app = with_agents();
    app.cwd = "/work/repo".into();
    app.board = true;
    insta::assert_snapshot!("agents_narrow_fallback", screen(&app, 90, 16));
    assert_eq!(
        app.layout,
        openchef_config::Layout::Grid,
        "the fallback does not change the choice"
    );
}

/// R6.7c: `shift+tab` cycles the permission mode of new tasks from the settings'
/// default, `ctrl+t` the workspace mode; a submitted request carries both.
#[test]
fn shift_tab_and_ctrl_t_choose_the_modes_of_new_tasks() {
    let mut app = connected();
    app.default_permissions = "acceptEdits".into();
    assert_eq!(app.permissions(), "acceptEdits");
    let back_tab = Msg::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    app.update(back_tab.clone());
    assert_eq!(app.permissions(), "plan");
    app.update(back_tab.clone());
    app.update(back_tab.clone());
    assert_eq!(app.permissions(), "manual", "plan → auto → manual");
    app.default_permissions = "bypassPermissions".into();
    app.options.permissions = None;
    app.update(back_tab.clone());
    assert_eq!(app.permissions(), "manual", "bypass is never in the cycle");
    assert_eq!(app.mode(), "isolated");
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::CONTROL,
    )));
    assert_eq!(app.mode(), "team");
    assert!(
        app.notice
            .as_deref()
            .unwrap()
            .contains("running tasks keep theirs")
    );
    app.update(back_tab);
    let cmds = typed(&mut app, "add a refund rule");
    let [Cmd::ChatSend { choices, .. }] = cmds.as_slice() else {
        panic!("{cmds:?}");
    };
    assert_eq!(choices.permission_mode.as_deref(), Some("acceptEdits"));
    assert_eq!(choices.mode.as_deref(), Some("team"));
}

#[test]
fn the_status_line_command_runs_once_at_a_time() {
    let mut app = connected();
    assert!(
        !app.update(Msg::Tick)
            .iter()
            .any(|c| matches!(c, Cmd::StatusLine(_))),
        "no command configured"
    );
    app.statusline = Some("status.sh".into());
    let cmds = app.update(Msg::Tick);
    let Some(Cmd::StatusLine(input)) = cmds.iter().find(|c| matches!(c, Cmd::StatusLine(_))) else {
        panic!("{cmds:?}");
    };
    let input: serde_json::Value = serde_json::from_str(input).unwrap();
    assert_eq!(
        (
            &input["permissionMode"],
            &input["workspaceMode"],
            &input["openTasks"]
        ),
        (&json!("manual"), &json!("isolated"), &json!(1))
    );
    assert!(
        !app.update(Msg::Tick)
            .iter()
            .any(|c| matches!(c, Cmd::StatusLine(_))),
        "still running: not started again"
    );
    app.update(Msg::StatusLine(Ok(vec![
        "⎇ main · 3 files".into(),
        "two".into(),
        "three".into(),
    ])));
    assert_eq!(app.status_extra, ["⎇ main · 3 files", "two"]);
    app.update(Msg::StatusLine(Err("took longer than 1 s".into())));
    assert_eq!(app.status_extra, ["status line: took longer than 1 s"]);
    assert!(
        app.update(Msg::Tick)
            .iter()
            .any(|c| matches!(c, Cmd::StatusLine(_)))
    );
}

/// R6.6 (D-058): conhost's look, the console glyph set with `no_color`; the same
/// screens as `wide_screen`, `agent_layouts` and `footer`, drawn without a colour.
#[test]
fn console_glyphs_without_colour() {
    let console = |mut app: App| {
        app.glyphs = openchef_tui::glyphs::Glyphs::Console;
        app.no_color = true;
        app
    };
    let app = console(live());
    insta::assert_snapshot!("wide_screen_console", screen(&app, 100, 16));
    assert_colourless(&app, 100, 16);
    let mut app = console(with_agents());
    app.cwd = "/work/repo".into();
    app.board = true;
    insta::assert_snapshot!("agents_grid_console", screen(&app, 140, 24));
    assert_colourless(&app, 140, 24);
    app.options.permissions = Some("acceptEdits".into());
    app.status_extra = vec!["⎇ main · +14 −3".into()];
    let footer = screen(&app, 120, 24);
    let tail: Vec<&str> = footer.lines().rev().take(6).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    insta::assert_snapshot!("footer_accept_edits_console", tail.join("\n"));
}

/// Every cell of `app` drawn at `w`×`h` keeps the terminal's own colours.
fn assert_colourless(app: &App, w: u16, h: u16) {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| openchef_tui::view::view(app, f)).unwrap();
    let reset = ratatui::style::Color::Reset;
    for cell in &t.backend().buffer().content {
        assert_eq!((cell.fg, cell.bg), (reset, reset), "{:?}", cell.symbol());
    }
}

#[test]
fn footer() {
    let mut app = with_agents();
    app.cwd = "/work/repo".into();
    app.options.permissions = Some("acceptEdits".into());
    app.status_extra = vec!["⎇ main · +14 −3".into()];
    let tail = |s: String| {
        s.lines()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n")
    };
    insta::assert_snapshot!("footer_accept_edits", tail(screen(&app, 120, 24)));
    app.options.permissions = Some("plan".into());
    app.options.mode = Some("team".into());
    app.status_extra.clear();
    insta::assert_snapshot!("footer_plan_team", tail(screen(&app, 120, 24)));
}

#[test]
fn agent_cells_show_how_long_they_ran() {
    let mut app = with_agents();
    app.now = Some(time::macros::datetime!(2026-11-30 10:05:12 UTC));
    let s = screen(&app, 140, 24);
    assert!(s.contains("4m12s"), "claude started 10:01: {s}");
    assert!(s.contains("2m12s"), "agy started 10:03");
}

/// R6.7e: codex's request waits: its cell carries the question, the task list a badge.
#[test]
fn a_waiting_request_marks_its_agent() {
    let mut app = with_agents();
    app.cwd = "/work/repo".into();
    app.board = true;
    let mut r = request(7, "file_change", "prisma/migrations/0012_refund.sql", &[]);
    r.agent = "codex".into();
    r.tool = Some("Edit".into());
    app.update(Msg::Approvals(vec![r]));
    // Later: typing steps the box aside (D-047); the marks stay.
    app.update(key(KeyCode::Char('x')));
    app.update(ctrl('u'));
    insta::assert_snapshot!("agents_request", screen(&app, 140, 24));
}

/// D-056: a permission request reads and answers as Claude Code's prompt: ↑↓ and
/// enter or a number; "don't ask again" for the project when the daemon found rules;
/// "never ask again"; esc is "No", and with "No" highlighted the typed text tells the
/// agent what to do instead.
#[test]
fn a_permission_request_answers_like_claude_code() {
    let remembering = |id: i64, remember: Option<openchef_api::Remember>| {
        Cmd::Decide(openchef_api::DecideParams {
            id,
            verdict: openchef_api::Verdict::Allow,
            text: None,
            remember,
        })
    };
    let open = |options: &[&str]| {
        let mut app = connected();
        let mut asked = request(7, "command", "npm test", options);
        // #528: the agent `opus` runs haiku for this task; the box names what runs.
        asked.runs = Some("claude · haiku".into());
        app.update(Msg::Approvals(vec![asked]));
        assert!(app.modal.is_some());
        app
    };
    let mut app = open(&["Bash(npm test:*)"]);
    insta::assert_snapshot!("permission_box", screen(&app, 100, 20));
    app.update(key(KeyCode::Down));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        [remembering(7, Some(openchef_api::Remember::Project))]
    );
    let mut app = open(&["Bash(npm test:*)"]);
    assert_eq!(app.update(key(KeyCode::Char('1'))), [remembering(7, None)]);
    let mut app = open(&["Bash(npm test:*)"]);
    assert_eq!(
        app.update(key(KeyCode::Char('4'))),
        [remembering(7, Some(openchef_api::Remember::Everything))]
    );
    // Nothing to remember: Yes, No, never ask again.
    let mut app = open(&[]);
    assert_eq!(
        app.update(key(KeyCode::Char('3'))),
        [remembering(7, Some(openchef_api::Remember::Everything))]
    );
    // "No" by number highlights it; what is typed goes with the refusal.
    let mut app = open(&[]);
    assert_eq!(app.update(key(KeyCode::Char('2'))), Vec::new());
    for c in "use make test".chars() {
        app.update(key(KeyCode::Char(c)));
    }
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        [decide(
            7,
            openchef_api::Verdict::Deny,
            Some("use make test")
        )]
    );
    let mut app = open(&[]);
    assert_eq!(
        app.update(key(KeyCode::Esc)),
        [decide(7, openchef_api::Verdict::Deny, None)],
        "esc is No"
    );
}

#[test]
fn notable_events_show_above_the_input_and_ctrl_e_lists_them() {
    let mut app = with_agents();
    let mut integrated = ev(A, EventKind::StepIntegrated);
    (integrated.step, integrated.status) = (Some(1), Some("integrated".into()));
    app.update(Msg::Event(Box::new(integrated)));
    let mut said = ev(A, EventKind::Agent);
    said.attempt = Some(1);
    app.update(Msg::Event(Box::new(said)));
    assert_eq!(
        app.happenings
            .iter()
            .map(|h| h.line.as_str())
            .collect::<Vec<_>>(),
        [format!("00:00 {A} step 1 integrated (integrated)")]
    );
    app.notice = None;
    let s = screen(&app, 140, 24);
    assert!(
        s.contains(&format!(" event 00:00 {A} step 1 integrated")),
        "{s}"
    );
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('e'),
        KeyModifiers::CONTROL,
    )));
    assert_eq!(app.popup.as_ref().unwrap().lines.len(), 1);
}

#[test]
fn welcome_when_there_is_nothing_yet() {
    let mut app = App::default();
    app.update(Msg::Connected);
    app.update(Msg::Tasks(Vec::new()));
    app.cwd = "/work/repo".into();
    insta::assert_snapshot!("welcome", screen(&app, 120, 24));
}

/// #704: with no coding CLI installed the first screen says so and what to do,
/// instead of asking what to build.
#[test]
fn welcome_without_any_cli_says_how_to_get_one() {
    let mut app = App::default();
    app.update(Msg::Connected);
    app.update(Msg::Tasks(Vec::new()));
    app.cwd = "/work/repo".into();
    let missing = |runtime| openchef_config::RuntimeStatus {
        runtime,
        binary: "x".into(),
        found: false,
        path: None,
        version: None,
        login: openchef_config::Login::Unknown,
        login_detail: None,
        problem: None,
        confined_only: false,
    };
    app.update(Msg::Clis(Box::new(openchef_tui::clis::Detected {
        native: vec![
            missing(openchef_config::Runtime::Claude),
            missing(openchef_config::Runtime::Codex),
        ],
        ..openchef_tui::clis::Detected::default()
    })));
    let shown = screen(&app, 100, 24);
    assert!(shown.contains("No coding CLI is installed"), "{shown}");
    assert!(shown.contains("/clis"), "{shown}");
    assert!(!shown.contains("What should we build"), "{shown}");
    assert!(!shown.contains("fix the flaky login test"), "{shown}");
}

/// D-049 acceptance: the empty screen says what kind of folder new tasks run in.
#[test]
fn welcome_names_the_folder_kind() {
    for (name, kind) in [
        ("welcome_git", "git repository"),
        ("welcome_folder", "folder — changes tracked by OpenChef"),
        (
            "welcome_plain",
            "home folder — name a project to work in it, or /cd",
        ),
    ] {
        let mut app = App::default();
        app.update(Msg::Connected);
        app.update(Msg::Tasks(Vec::new()));
        app.cwd = "/work/notes".into();
        app.cwd_kind = Some(kind.to_owned());
        insta::assert_snapshot!(name, screen(&app, 120, 24));
    }
}

/// D-089: a message naming a project goes to Chef at once from the home folder; no
/// question holds it (Chef moves the work there itself).
#[test]
fn a_message_naming_a_project_goes_to_chef_at_once() {
    let mut app = connected();
    app.cwd = "/home/u".into();
    let cmds = typed(&mut app, "openchef'e devam");
    assert!(
        matches!(&cmds[..], [Cmd::ChatSend { text, dir, .. }] if text == "openchef'e devam" && dir == "/home/u"),
        "sent at once: {cmds:?}"
    );
    assert!(!screen(&app, 120, 24).contains("esc stay"));
}

#[test]
fn no_color_drops_every_colour() {
    let mut app = with_agents();
    app.no_color = true;
    let mut t = Terminal::new(TestBackend::new(140, 24)).unwrap();
    t.draw(|f| openchef_tui::view::view(&app, f)).unwrap();
    let buf = t.backend().buffer();
    assert!(
        buf.content
            .iter()
            .all(|c| c.fg == ratatui::style::Color::Reset && c.bg == ratatui::style::Color::Reset)
    );
    app.no_color = false;
    let plain = screen(&app, 140, 24);
    app.no_color = true;
    assert_eq!(screen(&app, 140, 24), plain, "the same glyphs and text");
}

fn settings() -> openchef_api::SettingsWire {
    serde_json::from_value(json!({
        "targets": ["chef", "claude", "codex"],
        "models": [["opus", "sonnet"], ["opus", "sonnet"], []],
        "pins": [{"column": "quality", "target": "claude", "model": "opus", "effort": "high"}],
        "active": ["economy", "economy", "economy"],
        "preview": [
            {"column": "economy", "target": "chef", "model": "opus", "effort": "medium"},
            {"column": "economy", "target": "claude", "model": "sonnet", "effort": "low"},
            {"column": "economy", "target": "codex", "model": "", "effort": "low"},
            {"column": "balanced", "target": "chef", "model": "opus", "effort": "high"},
            {"column": "balanced", "target": "claude", "model": "sonnet", "effort": "medium"},
            {"column": "balanced", "target": "codex", "model": "", "effort": "medium"},
            {"column": "quality", "target": "chef", "model": "opus", "effort": "max"},
            {"column": "quality", "target": "claude", "model": "opus", "effort": "high"},
            {"column": "quality", "target": "codex", "model": "", "effort": "high"}
        ]
    }))
    .unwrap()
}

/// The matrix a change sends: every one applies at once and stays (D-130).
fn kept(cmds: &[Cmd]) -> openchef_api::SettingsWire {
    let [
        Cmd::SetSettings {
            settings,
            persist: true,
        },
    ] = cmds
    else {
        panic!("{cmds:?}");
    };
    (**settings).clone()
}

fn pin_of(s: &openchef_api::SettingsWire, column: &str, target: &str) -> (String, String) {
    let p = s
        .pins
        .iter()
        .find(|p| p.column == column && p.target == target);
    let part = |v: Option<&String>| v.cloned().unwrap_or_else(|| "auto".to_owned());
    (
        part(p.and_then(|p| p.model.as_ref())),
        part(p.and_then(|p| p.effort.as_ref())),
    )
}

/// R6.7d, D-130: enter on a cell opens its models, enter there uses one; every change is
/// saved by itself, and an answer to an older change does not undo a newer one.
#[test]
fn the_model_picker_changes_a_model_at_once() {
    let mut app = connected();
    app.update(key(KeyCode::Char('/')));
    assert_eq!(typed(&mut app, "model"), [Cmd::GetSettings]);
    app.update(Msg::Settings(Box::new(settings())));
    app.update(key(KeyCode::Down)); // chef → claude
    assert_eq!(app.update(key(KeyCode::Enter)), [], "opens the list");
    app.update(Msg::Scroll(false)); // opus: the wheel moves the list too (#645)
    app.update(key(KeyCode::Down)); // sonnet
    let first = kept(&app.update(key(KeyCode::Enter)));
    let auto = "auto".to_owned();
    assert_eq!(
        pin_of(&first, "economy", "claude"),
        ("sonnet".to_owned(), auto)
    );
    assert_eq!(app.notice.as_deref(), Some("claude: model sonnet saved"));

    let second = kept(&app.update(key(KeyCode::Char('e')))); // auto → low
    app.update(Msg::Settings(Box::new(first)));
    let third = kept(&app.update(key(KeyCode::Char('e')))); // low → medium
    let cell = |s: &_| pin_of(s, "economy", "claude");
    assert_eq!(cell(&second), ("sonnet".to_owned(), "low".to_owned()));
    assert_eq!(cell(&third), ("sonnet".to_owned(), "medium".to_owned()));
    app.update(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

/// ← goes back and → forward on the choice rows, around the ends (user, 2026-12-23).
#[test]
fn the_model_pickers_choices_go_both_ways() {
    let mut app = connected();
    typed(&mut app, "/model");
    app.update(Msg::Settings(Box::new(settings())));
    app.update(key(KeyCode::Up)); // selection
    let mut strategy = |code| kept(&app.update(key(code))).strategy;
    assert_eq!(strategy(KeyCode::Right).as_deref(), Some("weighted"));
    assert_eq!(strategy(KeyCode::Left), None, "back to auto");
    assert_eq!(strategy(KeyCode::Left).as_deref(), Some("ordered"));
    app.update(key(KeyCode::Up)); // profile
    let mut profile = |code| kept(&app.update(key(code))).profile;
    assert_eq!(profile(KeyCode::Right).as_deref(), Some("minimal"));
    assert_eq!(profile(KeyCode::Right).as_deref(), Some("economy"));
    assert_eq!(profile(KeyCode::Left).as_deref(), Some("minimal"));
}

/// A pin in a column nothing runs in looked like a change that did not work (user,
/// 2026-12-23): the cursor starts in the column in use, `●` marks it, and a change
/// elsewhere says so.
#[test]
fn the_model_picker_shows_the_column_in_use() {
    let mut app = connected();
    typed(&mut app, "/model");
    let mut s = settings();
    s.active = ["balanced", "economy", ""].map(str::to_owned).to_vec();
    app.update(Msg::Settings(Box::new(s)));
    let out = screen(&app, 80, 24);
    assert!(row_has(&out, " chef ", "medium  ● opus"), "{out}");
    assert!(row_has(&out, " claude ", "● sonnet    low"), "{out}");
    assert!(
        !row_has(&out, " codex ", "●"),
        "unknown is not marked: {out}"
    );
    app.update(key(KeyCode::Char('e')));
    assert_eq!(app.notice.as_deref(), Some("chef: effort low saved"));
    app.update(key(KeyCode::Right));
    app.update(key(KeyCode::Char('e')));
    assert_eq!(
        app.notice.as_deref(),
        Some("chef: effort low saved for quality, but chef runs in balanced now (●)")
    );
}

fn office_config() -> openchef_api::ConfigWire {
    serde_json::from_value(json!({
        "pools": [{"pool": "claude", "max_concurrent": 2}, {"pool": "codex", "max_concurrent": 1}],
        "reserve_percent": 20,
        "spare_below_percent": 40,
        "auto_start": false,
        "merge": "auto",
        "overrule_window": 2
    }))
    .unwrap()
}

/// R7.O6: `/settings` reads the file's values, changes them with ←→ and saves them;
/// Chef's model row leads to `/model`.
#[test]
fn the_settings_screen_edits_and_saves_config() {
    let mut app = connected();
    app.update(key(KeyCode::Char('/')));
    assert_eq!(typed(&mut app, "settings"), [Cmd::GetConfig]);
    app.update(Msg::Config(Box::new(office_config())));
    insta::assert_snapshot!(screen(&app, 100, 24));

    app.update(key(KeyCode::Right)); // claude: 2 → 3
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Left)); // codex stays at 1, the least
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down)); // auto start
    app.update(key(KeyCode::Right)); // → on
    app.update(key(KeyCode::Down)); // merge
    app.update(key(KeyCode::Right)); // → ask
    app.update(key(KeyCode::Down)); // reserve
    for _ in 0..40 {
        app.update(key(KeyCode::Right));
    }
    let cmds = app.update(key(KeyCode::Enter));
    let [Cmd::SetConfig(c)] = cmds.as_slice() else {
        panic!("{cmds:?}");
    };
    assert_eq!(
        (c.pools[0].max_concurrent, c.pools[1].max_concurrent),
        (3, 1)
    );
    assert!(c.auto_start);
    assert_eq!(c.merge, "ask");
    assert_eq!(c.reserve_percent, 49, "the reserve stops below half");
    // #148, D-071: the save is reloaded at once; only what needs it says restart.
    let saved = c.clone();
    let after = |app: &mut App, reload| {
        app.update(Msg::ConfigSaved {
            config: saved.clone(),
            reload,
        });
        app.notice.clone().unwrap_or_default()
    };
    let live = openchef_api::ReloadWire {
        live: vec!["chef.merge".into()],
        restart: Vec::new(),
    };
    let notice = after(&mut app, Ok(live));
    assert!(
        notice.contains("applied") && !notice.contains("daemon stop"),
        "{notice}"
    );
    let partly = openchef_api::ReloadWire {
        live: vec!["chef.merge".into()],
        restart: vec!["pools.claude.max_concurrent".into()],
    };
    let notice = after(&mut app, Ok(partly));
    assert!(
        notice.contains("pools.claude.max_concurrent") && notice.contains("openchef daemon stop"),
        "{notice}"
    );
    let notice = after(&mut app, Err("config.toml: bad value".into()));
    assert!(
        notice.contains("not applied") && notice.contains("bad value"),
        "{notice}"
    );
    assert!(matches!(
        app.update(key(KeyCode::Char('s'))).as_slice(),
        [Cmd::SetConfig(_)]
    ));

    // D-068's window: seconds, `off` at 0, at most a few seconds.
    app.update(key(KeyCode::Down)); // spare below
    app.update(key(KeyCode::Down)); // overrule window
    for _ in 0..3 {
        app.update(key(KeyCode::Left));
    }
    assert!(screen(&app, 100, 24).contains(" off "), "0 is off");
    let cmds = app.update(key(KeyCode::Enter));
    assert!(
        matches!(cmds.as_slice(), [Cmd::SetConfig(c)] if c.overrule_window == 0),
        "{cmds:?}"
    );
    for _ in 0..40 {
        app.update(key(KeyCode::Right));
    }
    let cmds = app.update(key(KeyCode::Enter));
    assert!(
        matches!(cmds.as_slice(), [Cmd::SetConfig(c)] if c.overrule_window == 10),
        "{cmds:?}"
    );

    for _ in 0..5 {
        app.update(key(KeyCode::Up)); // Chef's model
    }
    assert_eq!(app.update(key(KeyCode::Enter)), [Cmd::GetSettings]);
    app.update(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

/// R6.6 risk 9: every ctrl key has a slash command, for terminals that keep the key.
#[test]
fn ctrl_keys_have_slash_commands() {
    let mut app = connected();
    let side = app.side;
    typed(&mut app, "/side");
    assert_eq!(app.side, !side, "/side is ctrl+b");
    typed(&mut app, "/events");
    assert_eq!(
        app.popup.as_ref().map(|p| p.title.as_str()),
        Some("events"),
        "/events is ctrl+e"
    );
    app.update(key(KeyCode::Esc));
    typed(&mut app, "/debate");
    let o = app.opened.as_ref().unwrap();
    assert!(o.debate && o.id == A, "/debate is ctrl+o; it opens a task");
}

/// #502: a pin no agent can take shows a `⊘` that fits its column and says why; a cell
/// changed with `m` drops the daemon's preview until it is applied.
#[test]
fn the_model_picker_marks_a_pin_no_agent_can_take() {
    let mut app = connected();
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "model");
    let mut s = settings();
    s.pins.push(
        serde_json::from_value(json!({"column": "economy", "target": "claude", "model": "haiku"}))
            .unwrap(),
    );
    for p in &mut s.preview {
        if p.column == "economy" && p.target == "claude" {
            p.model = String::new();
            p.effort = "none eligible".to_owned();
        }
    }
    s.models[1].push("haiku".to_owned());
    app.update(Msg::Settings(Box::new(s)));
    app.update(key(KeyCode::Down)); // chef → claude
    let out = screen(&app, 80, 24);
    let row = |name: &str| out.lines().find(|l| l.contains(name)).unwrap().to_owned();
    let (claude, codex) = (row(" claude "), row(" codex "));
    assert!(claude.contains("haiku     ⊘"), "{out}");
    assert_eq!(
        claude.find("sonnet").map(|i| claude[..i].chars().count()),
        codex
            .find("default   medium")
            .map(|i| codex[..i].chars().count()),
        "the row keeps its columns: {out}"
    );
    assert!(
        out.contains("no agent here runs this model"),
        "says why: {out}"
    );
    assert!(
        !out.contains("each pool pic "),
        "the head fits 80 columns: {out}"
    );

    app.update(key(KeyCode::Char('m'))); // the list, on haiku
    app.update(key(KeyCode::Up));
    app.update(key(KeyCode::Enter)); // sonnet
    let out = screen(&app, 80, 24);
    assert!(
        !row_has(&out, " claude ", "⊘"),
        "an edited cell drops the old preview: {out}"
    );
}

/// #563: `m` lists the models the CLI itself offers too. A list still being read is asked
/// for again and joins without losing an edit; a long name is cut in the matrix only.
#[test]
fn the_model_picker_offers_the_clis_own_models() {
    let mut app = connected();
    typed(&mut app, "/model");
    let mut s = settings();
    s.listed = serde_json::from_value(json!([
        {}, {}, {"problem": openchef_api::LIST_READING}
    ]))
    .unwrap();
    app.update(Msg::Settings(Box::new(s)));
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Char('e'))); // claude · economy
    app.update(key(KeyCode::Down)); // codex
    app.update(key(KeyCode::Char('m')));
    assert!(screen(&app, 80, 24).contains("reading the list…"));
    assert!(app.update(Msg::Tick).contains(&Cmd::GetListed));

    let mut models: Vec<String> = (0..30).map(|i| format!("gpt-{i}-a-long-name")).collect();
    models[0] = "gpt-6-luna".to_owned();
    app.update(Msg::Listed(
        serde_json::from_value(json!([{}, {}, {"models": models}])).unwrap(),
    ));
    assert!(!app.update(Msg::Tick).contains(&Cmd::GetListed), "all read");
    for _ in 0..40 {
        app.update(key(KeyCode::Down));
    }
    let out = screen(&app, 80, 24);
    assert!(
        out.contains("› gpt-29-a-long-name") && out.contains("of 31"),
        "the highlighted one stays in view: {out}"
    );
    let (column, row) = spot_in(&app, "gpt-28-a-long-name", 80, 24);
    app.update(Msg::Click(column, row));
    assert!(
        row_has(&screen(&app, 80, 24), " codex ", "gpt-28-a…"),
        "a click takes it"
    );
    app.update(key(KeyCode::Char('m')));
    app.update(key(KeyCode::Down));
    let settings = kept(&app.update(key(KeyCode::Enter)));
    let out = screen(&app, 80, 24);
    assert!(
        row_has(&out, " codex ", "gpt-29-a…") && out.contains("economy = gpt-29-a-long-name"),
        "{out}"
    );
    app.update(key(KeyCode::Char('m')));
    app.update(key(KeyCode::Esc));
    assert!(app.modal.is_some(), "esc leaves the list, not /model");
    let pin = |t: &str| pin_of(&settings, "economy", t);
    let auto = "auto".to_owned();
    assert_eq!(
        pin("codex"),
        ("gpt-29-a-long-name".to_owned(), auto.clone())
    );
    assert_eq!(pin("claude"), (auto, "low".to_owned()));
}

/// With all six runtimes set up the matrix fits 80×24, its keys included.
#[test]
fn the_model_picker_fits_every_cli_at_24_rows() {
    let mut app = connected();
    typed(&mut app, "/model");
    let mut s = settings();
    s.targets = [
        "chef", "agy", "codex", "cursor", "claude", "opencode", "acp",
    ]
    .map(str::to_owned)
    .to_vec();
    s.preview[0].effort = "none eligible".to_owned();
    app.update(Msg::Settings(Box::new(s)));
    let out = screen(&app, 80, 24);
    assert!(
        out.contains("enter model · e effort")
            && out.contains("saves at once")
            && out.contains("no agent here runs this model"),
        "{out}"
    );
}

/// A box with more rows than the screen follows the chosen one, and says where it is.
#[test]
fn a_long_box_follows_the_chosen_row() {
    let mut app = connected();
    app.cwd = "/work/repo".into();
    typed(&mut app, "/resume");
    app.update(Msg::Conversations {
        list: (1..=40)
            .map(|i| conversation(i, &format!("chat number {i}.")))
            .collect(),
        resume: true,
    });
    let out = screen(&app, 80, 24);
    assert!(out.contains("› chat number 1."), "{out}");
    assert!(
        out.contains(" of 43 "),
        "the box says there is more:\n{out}"
    );
    for i in 2..=40 {
        app.update(key(KeyCode::Down));
        let out = screen(&app, 80, 24);
        assert!(out.contains(&format!("› chat number {i}.")), "{i}:\n{out}");
    }
    assert!(
        screen(&app, 80, 24).contains("enter open"),
        "the keys, at the end"
    );

    let mut app = connected();
    typed(&mut app, "/settings");
    app.update(Msg::Config(Box::new(office_config())));
    for _ in 0..12 {
        app.update(key(KeyCode::Down));
    }
    let out = screen(&app, 80, 14);
    assert!(out.contains("› New tasks run in"), "{out}");
}

/// A narrow `/model` leaves out profiles on the left, never the chosen one.
#[test]
fn a_narrow_model_picker_shows_the_chosen_column() {
    let mut app = connected();
    typed(&mut app, "/model");
    app.update(Msg::Settings(Box::new(settings())));
    let out = screen(&app, 62, 24);
    assert!(
        out.contains("economy   ") && out.contains("› chef"),
        "{out}"
    );
    app.update(key(KeyCode::Right));
    app.update(key(KeyCode::Right));
    for width in [40, 62] {
        let out = screen(&app, width, 24);
        let chef = out.lines().find(|l| l.contains("› chef")).unwrap();
        assert!(chef.contains("opus      max"), "{width}:\n{out}");
    }
    let mut s = settings();
    s.targets = [
        "chef", "agy", "codex", "cursor", "claude", "opencode", "acp",
    ]
    .map(str::to_owned)
    .to_vec();
    app.update(Msg::Settings(Box::new(s)));
    for _ in 0..6 {
        app.update(key(KeyCode::Down));
    }
    let out = screen(&app, 62, 20);
    assert!(out.contains("quality") && out.contains("› acp"), "{out}");
}

/// A click on a scrolled box means the row under the pointer.
#[test]
fn a_click_on_a_scrolled_box_takes_the_row_it_shows() {
    let mut app = connected();
    typed(&mut app, "/quick");
    app.update(Msg::Settings(Box::new(settings())));
    for _ in 0..7 {
        app.update(key(KeyCode::Down));
    }
    let out = screen(&app, 78, 12);
    assert!(out.contains("❯ Profile"), "{out}");
    let (y, line) = out
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("❯ Profile"))
        .unwrap();
    let x = line.chars().position(|c| c == '›').unwrap();
    let before = format!("{:?}", app.modal);
    app.update(Msg::Click(x.try_into().unwrap(), y.try_into().unwrap()));
    assert_ne!(
        before,
        format!("{:?}", app.modal),
        "the arrow steps the row"
    );
}

fn row_has(out: &str, name: &str, text: &str) -> bool {
    out.lines().any(|l| l.contains(name) && l.contains(text))
}

#[test]
fn model_picker() {
    let mut app = connected();
    app.cwd = "/work/repo".into();
    app.update(key(KeyCode::Char('/')));
    typed(&mut app, "model");
    app.update(Msg::Settings(Box::new(settings())));
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Right));
    app.update(key(KeyCode::Right));
    insta::assert_snapshot!(screen(&app, 120, 24));
}

/// D-089: when Chef moves the work, the screen follows it to that project and the
/// conversation it continues in; `/cd` still moves by hand.
#[test]
fn the_screen_follows_chef_to_the_project_and_cd_moves() {
    let here = tempfile::tempdir().unwrap();
    let mut app = connected();
    app.cwd = "/home/u".into();
    typed(&mut app, "openchef'e devam");
    app.update(Msg::ChatSent(Box::new(openchef_api::ChatSent {
        conversation: conversation(4, "openchef'e devam"),
        message: said(10, 4, "user", "openchef'e devam"),
    })));
    let mut moved = said(
        11,
        4,
        "chef",
        "Moved to /work/openchef: the work continues there.",
    );
    moved.moved_to = Some(openchef_api::MovedWire {
        conversation: 9,
        folder: "/work/openchef".into(),
    });
    let cmds = app.update(Msg::ChatMessage(Box::new(moved)));
    assert_eq!(app.cwd, "/work/openchef");
    assert_eq!(app.chat.id, Some(9));
    assert!(
        cmds.contains(&Cmd::ChatUnwatch(4))
            && cmds.contains(&Cmd::ChatWatch(9))
            && cmds.contains(&Cmd::FolderKind("/work/openchef".into())),
        "{cmds:?}"
    );
    let cmds = typed(&mut app, "and the tests");
    assert!(
        matches!(&cmds[..], [Cmd::ChatSend { conversation: Some(9), dir, .. }] if dir == "/work/openchef"),
        "the next message goes to the new conversation: {cmds:?}"
    );
    let canon = openchef_tui::folders::canonical(here.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    typed(&mut app, &format!("/cd {}", here.path().display()));
    assert_eq!(app.cwd, canon);
}

/// #105: `/cd` never runs git on a key press: the kind is asked for with a command,
/// and an answer for a folder the user has left since is dropped.
#[test]
fn cd_asks_for_the_folder_kind() {
    let here = tempfile::tempdir().unwrap();
    let there = tempfile::tempdir().unwrap();
    let mut app = connected();
    app.cwd = here.path().to_string_lossy().into_owned();
    app.cwd_kind = Some("git repository".into());
    let cmds = typed(&mut app, &format!("/cd {}", there.path().display()));
    let [Cmd::FolderKind(dir), Cmd::WatchApprovals(_)] = cmds.as_slice() else {
        panic!("{cmds:?}");
    };
    assert_eq!(*dir, app.cwd);
    assert_eq!(app.cwd_kind, None, "the old folder's kind is gone");
    app.update(Msg::FolderKind {
        dir: here.path().to_string_lossy().into_owned(),
        kind: "git repository".into(),
        branch: Some("main".into()),
    });
    assert_eq!(app.cwd_branch, None, "nor its branch");
    assert_eq!(app.cwd_kind, None, "a stale answer is dropped");
    app.update(Msg::FolderKind {
        dir: dir.clone(),
        kind: "folder — changes tracked by OpenChef".into(),
        branch: None,
    });
    assert_eq!(
        app.cwd_kind.as_deref(),
        Some("folder — changes tracked by OpenChef")
    );
}

/// R6.6: `text` as a Turkish Q keyboard sends it on Windows: the characters that need
/// `AltGr` arrive with `ctrl+alt`, and every key has a release.
fn turkish_keys(text: &str) -> Vec<KeyEvent> {
    use crossterm::event::KeyEventKind;
    let altgr = ['\\', '@', '#', '$', '{', '}', '[', ']', '|', '~', '€'];
    text.chars()
        .flat_map(|c| {
            let mods = if altgr.contains(&c) {
                KeyModifiers::CONTROL | KeyModifiers::ALT
            } else {
                KeyModifiers::NONE
            };
            [
                KeyEvent::new_with_kind(KeyCode::Char(c), mods, KeyEventKind::Press),
                KeyEvent::new_with_kind(KeyCode::Char(c), mods, KeyEventKind::Release),
            ]
        })
        .collect()
}

/// Feeds `text` through the Windows key rules, as the input thread does.
fn type_on_windows(app: &mut App, text: &str) {
    let mut keys = openchef_tui::keys::Normaliser::new(openchef_tui::keys::Platform::Windows);
    for k in turkish_keys(text) {
        if let Some(k) = keys.key(k) {
            app.update(Msg::Key(k));
        }
    }
}

/// R6.6 risk 1: `AltGr` characters land in the input from every focus, once each.
#[test]
fn altgr_characters_are_typed_from_every_focus() {
    for focus in [Focus::Input, Focus::List, Focus::Task, Focus::Agents] {
        let mut app = connected();
        app.focus = focus;
        type_on_windows(&mut app, r"C:\work @a #1 {x} [y] | ~ $ €");
        assert_eq!(
            app.input.text(),
            r"C:\work @a #1 {x} [y] | ~ $ €",
            "from {focus:?}"
        );
        assert_eq!(app.focus, Focus::Input);
    }
}

/// R6.6 risk 1: a question's answer box takes `AltGr` characters too.
#[test]
fn altgr_characters_reach_a_question_answer() {
    let mut app = connected();
    app.update(Msg::Approvals(vec![request(
        8,
        "question",
        "Which path?",
        &[],
    )]));
    type_on_windows(&mut app, r"C:\data @prod");
    let Some(openchef_tui::Modal::Approvals { answer, .. }) = &app.modal else {
        panic!("the question box is open: {:?}", app.modal);
    };
    assert_eq!(answer.text(), r"C:\data @prod");
}

/// R6.6 risk 2: a paste goes into the input with its lines and starts nothing.
#[test]
fn a_paste_keeps_its_lines_and_never_submits() {
    let mut app = connected();
    assert_eq!(app.update(Msg::Paste("a\nb\r\nc\n".into())), Vec::new());
    assert_eq!(app.input.text(), "a\nb\nc");
    app.update(Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)));
    assert_eq!(app.input.text(), "a\nb\nc\n", "alt+enter: a new line");
    app.update(key(KeyCode::Backspace));
    let shown = screen(&app, 80, 24);
    let rows: Vec<&str> = shown.lines().filter(|l| l.starts_with('│')).collect();
    assert!(
        rows.len() >= 3
            && rows[0].starts_with("│ › a")
            && rows[1].starts_with("│   b")
            && rows[2].starts_with("│   c"),
        "{shown}"
    );
    app.focus = Focus::List;
    assert_eq!(app.update(Msg::Paste("\td".into())), Vec::new());
    assert_eq!(app.input.text(), "a\nb\nc d", "from another focus too");
    assert_eq!(app.focus, Focus::Input);

    // The box waits while the input holds text.
    app.update(ctrl('u'));
    app.update(Msg::Approvals(vec![request(
        8,
        "question",
        "Which database?",
        &["sqlite", "postgres"],
    )]));
    assert_eq!(
        app.update(Msg::Paste("1\n".into())),
        Vec::new(),
        "a pasted digit picks no option"
    );
    let Some(openchef_tui::Modal::Approvals { answer, .. }) = &app.modal else {
        panic!("the question box is open");
    };
    assert_eq!(answer.text(), "1");
}

/// R6.6 risk 2: a permission request takes choices only; a paste there does nothing.
#[test]
fn a_paste_at_a_permission_request_does_nothing() {
    let mut app = connected();
    app.update(Msg::Approvals(vec![request(
        9,
        "command",
        "rm -rf build",
        &[],
    )]));
    assert_eq!(app.update(Msg::Paste("1".into())), Vec::new());
    assert!(app.modal.is_some(), "still waiting for a choice");
}

/// R6.6 risk 4: conhost's resize carries the buffer size (9001 rows); the page is the
/// height actually drawn.
#[test]
fn the_page_is_the_drawn_height() {
    let mut app = connected();
    app.update(Msg::Resize(9002));
    let mut t = Terminal::new(TestBackend::new(120, 30)).unwrap();
    openchef_tui::view::draw(&mut t, &mut app).unwrap();
    assert_eq!(app.rows, 30);
}

/// R6.6 risk 8: `ctrl+break` or closing the console ends the session as `/quit` does,
/// so the terminal is restored.
#[test]
fn the_console_can_end_the_session() {
    let mut app = connected();
    assert_eq!(app.update(Msg::Leave), Vec::new());
    assert!(app.quit);
}

/// #146: once a plan is answered its box stays closed while the task list still says
/// `awaiting_approval` (the daemon's answer lags the key), and a box whose plan no
/// longer waits closes by itself; in a real terminal it stayed up until the task was
/// done and hid the next request.
#[test]
fn an_answered_plan_does_not_come_back() {
    let mut app = connected();
    app.update(key(KeyCode::Enter));
    let mut waiting = detail(A);
    waiting.task.status = "awaiting_approval".into();
    app.update(Msg::Detail(Box::new(waiting.clone())));
    app.update(Msg::Plan(Box::new(plan_result(A))));
    assert_eq!(
        app.update(key(KeyCode::Char('1'))),
        [Cmd::ApprovePlan(A.into())]
    );

    // The refresh that was already on its way still sees the plan waiting.
    let reopened = app.update(Msg::Detail(Box::new(waiting.clone())));
    assert!(
        reopened.iter().all(|c| !matches!(c, Cmd::GetPlan(_))) && app.modal.is_none(),
        "the answered plan came back: {reopened:?}"
    );
    app.update(Msg::Tick);
    assert!(app.modal.is_none(), "a tick brought it back");

    // A box open for a plan answered elsewhere (CLI) closes once the task moves on.
    let mut app = connected();
    app.update(key(KeyCode::Enter));
    app.update(Msg::Detail(Box::new(waiting)));
    app.update(Msg::Plan(Box::new(plan_result(A))));
    assert!(app.modal.is_some());
    let mut running = detail(A);
    running.task.status = "running".into();
    app.update(Msg::Detail(Box::new(running)));
    assert!(app.modal.is_none(), "the box outlived its plan");
}

/// #152: on a narrow terminal nothing is cut mid-word: `/` popup descriptions end in
/// `…`, and the header keeps the project's name.
#[test]
fn narrow_lines_end_in_an_ellipsis_or_whole_items() {
    let mut app = connected();
    app.cwd = "/private/tmp/a-folder-with-a-rather-long-name/and-deeper".into();
    app.update(key(KeyCode::Char('/')));
    let s = screen(&app, 80, 24);
    let long = s.lines().find(|l| l.contains("/agent")).unwrap();
    assert!(
        long.ends_with('…') && long.chars().count() <= 80,
        "{long:?}"
    );
    app.update(key(KeyCode::Up));
    let s = screen(&app, 80, 24);
    let help = s.lines().find(|l| l.contains("this list")).unwrap();
    assert!(
        help.ends_with("this list"),
        "a short one stays whole: {help:?}"
    );

    app.update(key(KeyCode::Esc));
    let s = screen(&app, 90, 20);
    let header = s.lines().next().unwrap();
    // #422: the project's name, not the folder's path.
    assert!(
        header.contains("◉ OpenChef · and-deeper ") && !header.contains('/'),
        "{header:?}"
    );
}

fn sandbox_ok() -> Msg {
    Msg::SandboxCheck(Box::new(openchef_api::SandboxCheckWire {
        supported: true,
        reason: Some("seatbelt: enforced".into()),
    }))
}

/// The panel's row that starts with `label`, as shown.
fn quick_row(app: &App, label: &str) -> String {
    screen(app, 120, 30)
        .lines()
        .find(|l| l.contains(&format!(" {label} ")) && l.contains('‹'))
        .unwrap_or_else(|| panic!("no {label} row:\n{}", screen(app, 120, 30)))
        .to_owned()
}

/// #383: `/quick` and ctrl+s open the panel and read the profile, the sandbox mode and
/// away; ↑↓ move, ←→ change the value at once, and the line on the right explains the
/// value it now has.
#[test]
fn the_quick_panel_changes_each_row_and_explains_it() {
    use openchef_api::AwayWire;
    let mut app = connected();
    app.agent_names = vec!["opus".into(), "gpt".into()];
    assert_eq!(
        app.update(ctrl('s')),
        [Cmd::GetSettings, Cmd::GetConfig, Cmd::Away, Cmd::Chef]
    );
    app.update(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert_eq!(
        typed(&mut app, "/quick"),
        [Cmd::GetSettings, Cmd::GetConfig, Cmd::Away, Cmd::Chef]
    );
    app.update(Msg::Settings(Box::new(settings())));
    insta::assert_snapshot!("quick_panel", screen(&app, 120, 30));
    // On 56×20 every row still shows; only the selected one explains itself in full.
    let small = screen(&app, 56, 20);
    for label in [
        "Away",
        "Sandbox",
        "Chef",
        "Agent",
        "Permissions",
        "Steps",
        "Importance",
        "Profile",
    ] {
        assert!(small.contains(&format!(" {label} ")), "{label}:\n{small}");
    }
    assert!(
        small.contains("you are here: requests come to you"),
        "{small}"
    );

    // Away: the switch, through the daemon.
    let away_on = AwayWire {
        on: true,
        sandbox: true,
    };
    assert!(quick_row(&app, "Away").contains("you are here"));
    assert_eq!(app.update(key(KeyCode::Right)), [Cmd::SetAway(away_on)]);
    app.update(Msg::AwaySet(away_on));
    assert!(quick_row(&app, "Away").contains("‹ on ›"));
    assert!(quick_row(&app, "Away").contains("nothing asks you, Chef decides"));

    // Sandbox: normal → sandbox at once.
    app.update(key(KeyCode::Down));
    assert!(quick_row(&app, "Sandbox").contains("❯"));
    assert_eq!(app.update(key(KeyCode::Right)), [Cmd::SetSandbox(true)]);
    app.update(Msg::SandboxSet(true));
    assert!(quick_row(&app, "Sandbox").contains("new tasks start in the OS sandbox"));

    // Chef: its own test below.
    app.update(key(KeyCode::Down));

    // Agent: auto, then each agent, both ways.
    app.update(key(KeyCode::Down));
    assert!(quick_row(&app, "Agent").contains("routes each step"));
    app.update(key(KeyCode::Right));
    assert_eq!(app.options.agent.as_deref(), Some("opus"));
    assert!(quick_row(&app, "Agent").contains("new tasks go to opus"));
    app.update(key(KeyCode::Left));
    assert_eq!(app.options.agent, None);
    app.update(key(KeyCode::Left));
    assert_eq!(app.options.agent.as_deref(), Some("gpt"), "← wraps");

    // Permissions: shift+tab's cycle.
    app.update(key(KeyCode::Down));
    let before = app.permissions().to_owned();
    app.update(key(KeyCode::Right));
    assert_ne!(app.permissions(), before);
    assert!(quick_row(&app, "Permissions").contains(&format!("‹ {} ›", app.permissions())));

    // Mode.
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Right));
    assert_eq!(app.mode(), "team");
    assert!(quick_row(&app, "Steps").contains("side by side"));
    assert!(quick_row(&app, "Steps").contains("‹ in parallel ›"));

    // Importance: a floor, auto first.
    app.update(key(KeyCode::Down));
    assert!(quick_row(&app, "Importance").contains("the planner picks per step"));
    app.update(key(KeyCode::Right));
    app.update(key(KeyCode::Right));
    assert_eq!(app.options.importance.as_deref(), Some("high"));
    assert!(quick_row(&app, "Importance").contains("strongest models · high effort"));

    // Profile: written to [models] profile, applied live.
    app.update(key(KeyCode::Down));
    let cmds = app.update(key(KeyCode::Right));
    let [Cmd::SetSettings { settings, persist }] = cmds.as_slice() else {
        panic!("{cmds:?}");
    };
    assert!(*persist);
    assert_eq!(settings.profile.as_deref(), Some("minimal"));
    app.update(key(KeyCode::Right));
    assert!(quick_row(&app, "Profile").contains("less thinking, more work per quota"));
    app.update(key(KeyCode::Down));
    assert!(
        quick_row(&app, "Profile").contains("❯"),
        "the last row stays"
    );
}

/// #394: while away runs new tasks in the sandbox, the mode line and the quick panel
/// say so, though `[sandbox] default` is normal; away without the sandbox does not.
#[test]
fn away_shows_its_sandbox() {
    use openchef_api::AwayWire;
    let mut app = connected();
    let mode = |app: &App| {
        screen(app, 120, 30)
            .lines()
            .find(|l| l.contains("Away "))
            .unwrap()
            .to_owned()
    };
    assert!(mode(&app).contains("This computer ▾"), "{}", mode(&app));
    app.update(Msg::Away(AwayWire {
        on: true,
        sandbox: true,
    }));
    assert!(
        mode(&app).contains("▣ Sandbox while away ▾"),
        "{}",
        mode(&app)
    );
    typed(&mut app, "/quick");
    let row = quick_row(&app, "Sandbox");
    assert!(row.contains("‹ on (away) ›"), "{row}");
    assert!(row.contains("while you are away"), "{row}");
    app.update(key(KeyCode::Esc));

    app.update(Msg::Away(AwayWire {
        on: true,
        sandbox: false,
    }));
    assert!(mode(&app).contains("This computer ▾"), "{}", mode(&app));
    typed(&mut app, "/quick");
    assert!(quick_row(&app, "Sandbox").contains("‹ off ›"));
}

/// #383: turning the sandbox off from the panel keeps the D-067 confirmation, away or
/// not; a change Chef made while the panel is open shows up with the next reads.
#[test]
fn the_quick_panel_confirms_leaving_the_sandbox_and_follows_chef() {
    use openchef_api::AwayWire;
    let mut app = connected();
    app.sandbox = true;
    app.update(Msg::Away(AwayWire {
        on: true,
        sandbox: true,
    }));
    typed(&mut app, "/quick");
    app.update(key(KeyCode::Down));
    assert_eq!(app.update(key(KeyCode::Right)), [Cmd::SandboxCheck]);
    app.update(sandbox_ok());
    let shown = screen(&app, 120, 30);
    assert!(shown.contains("2. No, keep sandbox mode"), "{shown}");
    app.update(key(KeyCode::Char('2')));
    assert!(app.sandbox, "No keeps it");

    typed(&mut app, "/quick");
    // Chef turns away off while the panel is open; the panel reads it on the ticks.
    let mut reads = Vec::new();
    for _ in 0..openchef_tui::app::QUOTA_EVERY {
        reads.extend(app.update(Msg::Tick));
    }
    assert!(
        reads.contains(&Cmd::Away) && reads.contains(&Cmd::GetSettings),
        "{reads:?}"
    );
    app.update(Msg::Away(AwayWire {
        on: false,
        sandbox: false,
    }));
    assert!(quick_row(&app, "Away").contains("‹ off ›"));
}

/// #383: the Chef row chooses the runtime Chef runs on (`chef/set`): `auto` and the
/// configured runtimes; the value is the choice, the meaning says what Chef runs on now,
/// since the move happens at its next turn.
#[test]
fn the_quick_panel_chooses_chefs_runtime() {
    let mut app = connected();
    typed(&mut app, "/quick");
    app.update(Msg::Settings(Box::new(settings())));
    app.update(Msg::Chef(Box::new(openchef_api::ChefWire {
        state: "idle".into(),
        agent: Some("opus".into()),
        ..openchef_api::ChefWire::default()
    })));
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    let row = quick_row(&app, "Chef");
    assert!(row.contains("❯") && row.contains("‹ auto ›"), "{row}");
    assert!(
        row.contains("the router picks Chef's agent · now opus"),
        "{row}"
    );

    assert_eq!(
        app.update(key(KeyCode::Right)),
        [Cmd::SetChef(Some("claude".into()))]
    );
    assert!(
        quick_row(&app, "Chef").contains("‹ claude ›"),
        "shown at once"
    );
    assert_eq!(
        app.update(key(KeyCode::Right)),
        [Cmd::SetChef(Some("codex".into()))]
    );
    app.update(Msg::Chef(Box::new(openchef_api::ChefWire {
        state: "idle".into(),
        agent: Some("opus".into()),
        chosen: Some("codex".into()),
        ..openchef_api::ChefWire::default()
    })));
    let row = quick_row(&app, "Chef");
    assert!(row.contains("‹ codex ›"), "{row}");
    assert!(
        row.contains("Chef moves to codex at its next turn · now opus"),
        "{row}"
    );
    assert_eq!(
        app.update(key(KeyCode::Right)),
        [Cmd::SetChef(None)],
        "wraps to auto"
    );
    assert_eq!(
        app.update(key(KeyCode::Left)),
        [Cmd::SetChef(Some("codex".into()))]
    );
}

/// #383: the Chef row marks a runtime out of quota (with when it is back) or running
/// low; it stays selectable, and Chef moves once it can.
#[test]
fn the_quick_panel_marks_a_chef_runtime_out_of_quota() {
    let now = time::macros::datetime!(2026-12-09 12:00 UTC);
    let mut app = connected();
    app.now = Some(now);
    typed(&mut app, "/quick");
    app.update(Msg::Settings(Box::new(settings())));
    let runtime = |name: &str, health: &str, used: u8, ready: bool| openchef_api::ChefRuntimeWire {
        runtime: name.into(),
        pool: format!("{name}-pool"),
        health: health.into(),
        used: Some(used),
        ready,
        back_at: (!ready).then(|| now + time::Duration::minutes(102)),
    };
    let chef = |chosen: &str| {
        Msg::Chef(Box::new(openchef_api::ChefWire {
            state: "idle".into(),
            agent: Some("opus".into()),
            chosen: Some(chosen.into()),
            runtimes: vec![
                runtime("claude", "red", 90, true),
                runtime("codex", "exhausted", 100, false),
            ],
            ..openchef_api::ChefWire::default()
        }))
    };
    app.update(chef("codex"));
    let row = quick_row(&app, "Chef");
    assert!(row.contains("‹ codex ›"), "{row}");
    assert!(
        row.contains("⊘ out of quota · back in 1h42m · Chef stays on opus till then"),
        "{row}"
    );
    app.update(chef("claude"));
    let row = quick_row(&app, "Chef");
    assert!(
        row.contains("⚠ 90 % used · Chef moves to claude at its next turn · now opus"),
        "{row}"
    );
    let warned = openchef_tui::quick::lines(&app, 0, None, 200)
        .into_iter()
        .flat_map(|l| l.spans)
        .find(|s| s.content.contains('⚠'))
        .unwrap();
    assert_eq!(
        warned.style.fg,
        Some(ratatui::style::Color::Red),
        "#475: the warning is red"
    );
}

/// D-067: `/sandbox` compares the modes and asks, "No" first; `2` and `esc` keep the
/// mode, `1` saves the switch (the daemon starts new tasks by it); once saved the
/// status line says so.
#[test]
fn the_sandbox_switch_asks_first() {
    let mut app = connected();
    app.cwd = "/r".into();
    assert_eq!(typed(&mut app, "/sandbox"), [Cmd::SandboxCheck]);
    app.update(sandbox_ok());
    insta::assert_snapshot!("sandbox_box", screen(&app, 120, 24));
    assert_eq!(app.update(key(KeyCode::Char('2'))), Vec::new());
    assert!(app.modal.is_none() && !app.sandbox);
    assert_eq!(app.notice.as_deref(), Some("kept normal mode"));

    typed(&mut app, "/sandbox");
    app.update(sandbox_ok());
    app.update(key(KeyCode::Esc));
    assert!(app.modal.is_none() && !app.sandbox, "esc keeps it");

    typed(&mut app, "/sandbox");
    app.update(sandbox_ok());
    assert!(
        app.update(key(KeyCode::Enter)).is_empty(),
        "enter on the first highlight is No"
    );
    typed(&mut app, "/sandbox");
    app.update(sandbox_ok());
    assert_eq!(app.update(key(KeyCode::Char('1'))), [Cmd::SetSandbox(true)]);
    assert!(app.modal.is_none());
    assert!(!app.sandbox, "not before the daemon saved it");
    app.update(Msg::SandboxSet(true));
    assert!(app.sandbox);
    assert_eq!(
        app.notice.as_deref(),
        Some("Sandbox mode on: new tasks run in the sandbox.")
    );
    let tail = screen(&app, 120, 24);
    assert!(tail.contains("▣ Sandbox ▾"), "{tail}");
}

/// D-067: with a task running in this folder the box says it keeps its mode; where the
/// sandbox does not work it says why and offers only esc; keys typed just before the
/// box opened do not confirm.
#[test]
fn the_sandbox_box_notes_running_tasks_unsupported_and_guards_keys() {
    let mut app = connected();
    app.cwd = "/r".into(); // task A runs in /r
    typed(&mut app, "/sandbox");
    app.update(sandbox_ok());
    let s = screen(&app, 120, 24);
    assert!(
        s.contains("1 running task(s) keep normal mode until they finish."),
        "{s}"
    );
    app.update(key(KeyCode::Esc));

    typed(&mut app, "/sandbox");
    app.update(Msg::SandboxCheck(Box::new(
        openchef_api::SandboxCheckWire {
            supported: false,
            reason: Some("Landlock is not enabled in this kernel".into()),
        },
    )));
    let s = screen(&app, 120, 24);
    assert!(
        s.contains("The sandbox does not work here: Landlock is not enabled in this kernel")
            && !s.contains("Yes, switch"),
        "{s}"
    );
    assert!(app.update(key(KeyCode::Char('1'))).is_empty(), "no Yes");
    assert_eq!(app.update(key(KeyCode::Enter)), Vec::new());
    app.update(key(KeyCode::Esc));
    assert!(app.modal.is_none());

    let t = time::OffsetDateTime::UNIX_EPOCH;
    app.now = Some(t);
    typed(&mut app, "/sandbox");
    app.update(sandbox_ok());
    assert!(
        app.update(key(KeyCode::Char('1'))).is_empty(),
        "typed as the box appeared"
    );
    app.now = Some(t + time::Duration::seconds(1));
    assert_eq!(app.update(key(KeyCode::Char('1'))), [Cmd::SetSandbox(true)]);
}

/// D-067: the `/sandbox` box fits an 80-column terminal: nothing is cut.
#[test]
fn the_sandbox_box_fits_80_columns() {
    let mut app = connected();
    typed(&mut app, "/sandbox");
    app.update(sandbox_ok());
    let s = screen(&app, 80, 24);
    for want in [
        "only the task's worktree",
        "as the sandbox policy allows",
        "Chef decides all, in the sandbox",
        "pending requests shown to you",
    ] {
        assert!(s.contains(want), "{want:?} cut:\n{s}");
    }
}

/// #704: at 60 columns the `/sandbox` box puts each mode under the other, so nothing
/// is cut.
#[test]
fn the_sandbox_box_fits_60_columns() {
    let mut app = connected();
    typed(&mut app, "/sandbox");
    app.update(sandbox_ok());
    let s = screen(&app, 60, 30);
    for want in [
        "where your rules allow",
        "only the task's worktree",
        "as the sandbox policy allows",
        "routine → Chef, critical → you",
        "Chef decides all, in the sandbox",
        "2 s window after Chef allows",
        "pending requests shown to you",
    ] {
        assert!(s.contains(want), "{want:?} cut:\n{s}");
    }
}

/// #152, D-067: the `/settings` box fits an 80-column terminal: no value is cut, and a
/// wide one shows the labels whole.
#[test]
fn the_settings_box_fits_80_columns() {
    let mut app = connected();
    typed(&mut app, "/settings");
    app.update(Msg::Config(Box::new(office_config())));
    let s = screen(&app, 80, 24);
    for want in [
        "Chef's reserve ",
        "set in /model (enter)",
        "by itself",
        "normal mode ",
    ] {
        assert!(s.contains(want), "{want:?} cut:\n{s}");
    }
    assert!(!s.contains("kept for Chef"), "{s}");
    let s = screen(&app, 140, 24);
    for want in [
        "Chef's reserve — the share of Chef's CLI quota kept for Chef",
        "normal mode — change with /sandbox",
    ] {
        assert!(s.contains(want), "{want:?} cut:\n{s}");
    }
}

/// R7.C4: `/decisions` shows what Chef did to the opened task and why, from the top;
/// again, or `ctrl+o`, goes back to its events.
#[test]
fn the_chef_tab_lists_chefs_decisions() {
    let mut app = connected();
    app.update(Msg::Tasks(Vec::new()));
    typed(&mut app, "/decisions");
    assert_eq!(app.notice.as_deref(), Some("no task here yet"));
    let mut app = connected();
    typed(&mut app, "/decisions"); // opens the selected task
    let mut d = detail(A);
    d.chef = serde_json::from_value(json!([
        {"at": "2026-11-30T10:02:11Z", "agent": "opus", "tool": "approve",
         "message": "request 7 (cargo test): a read-only check, routine"},
        {"at": "2026-11-30T10:05:40Z", "agent": "opus", "tool": "restart",
         "message": "attempt 3: no event for 4 minutes, stuck on a prompt"}
    ]))
    .unwrap();
    app.update(Msg::Detail(Box::new(d)));
    let o = app.opened.as_ref().unwrap();
    assert!(o.decisions && !o.debate && o.report.is_none());
    assert_eq!(o.back, 2, "from the top once the detail is here");
    assert_eq!(app.focus, Focus::Task);
    insta::assert_snapshot!("chef_tab", screen(&app, 120, 16));
    app.update(ctrl('o'));
    let o = app.opened.as_ref().unwrap();
    assert!(o.debate && !o.decisions, "the debate replaces it");
    typed(&mut app, "/decisions");
    typed(&mut app, "/decisions");
    assert!(
        !app.opened.as_ref().unwrap().decisions,
        "back to the events"
    );
}

/// #248: a line longer than the task pane wraps instead of being cut at its edge.
#[test]
fn long_lines_in_the_task_pane_wrap() {
    let mut app = connected();
    app.focus = Focus::List;
    app.update(key(KeyCode::Enter));
    let mut d = detail(A);
    d.chef = serde_json::from_value(json!([
        {"at": "2026-11-30T10:02:11Z", "agent": "opus", "tool": "wait",
         "message": "waiting for quota: no eligible agent: pinned agent haiku cannot take the step because claude is full (2/2 sessions)"}
    ]))
    .unwrap();
    app.update(Msg::Detail(Box::new(d)));
    typed(&mut app, "/decisions");
    let shown = screen(&app, 80, 24);
    assert!(shown.contains("(2/2 sessions)"), "{shown}");
    insta::assert_snapshot!("task_pane_wraps", shown);
}

/// #146 round 3: the task pane wraps (#248), so an event's message is shown whole, and
/// the header's request line, which cannot wrap, ends with `…` where it is cut.
#[test]
fn event_messages_are_shown_whole_and_the_request_line_is_marked_cut() {
    let mut app = connected();
    app.focus = Focus::List;
    app.update(key(KeyCode::Enter));
    let mut d = detail(A);
    d.task.prompt = "add a discount code to the cart: SAVE10 takes 10% off the subtotal, unknown codes are refused".into();
    app.update(Msg::Detail(Box::new(d)));
    let long = "integration audit review skipped: no provider that implemented none of the steps: no agent outside providers claude: no eligible agent for high importance (tiers frontier); a step is never silently downgraded";
    app.update(Msg::Watched {
        id: A.into(),
        events: vec![notice(A, long)],
        omitted: 0,
    });
    let shown = screen(&app, 80, 24);
    assert!(shown.contains("silently downgraded"), "{shown}");
    assert!(shown.contains("unknown cod…"), "{shown}");
    insta::assert_snapshot!("whole_event_messages", shown);
}

fn said(id: i64, conversation: i64, role: &str, text: &str) -> openchef_api::MessageWire {
    serde_json::from_value(json!({
        "id": id, "conversation": conversation, "role": role, "text": text,
        "at": "2026-12-06T10:00:00Z"
    }))
    .unwrap()
}

fn conversation(id: i64, title: &str) -> openchef_api::ConversationWire {
    serde_json::from_value(json!({
        "id": id, "folder": "/work/repo", "title": title,
        "created_at": "2026-12-05T09:00:00Z", "updated_at": "2026-12-05T09:30:00Z"
    }))
    .unwrap()
}

/// R7.O4: the first message opens a conversation that is watched from then on;
/// Chef's answers arrive on the watch, each message shown once and in order.
#[test]
fn the_conversation_with_chef() {
    let mut app = connected();
    app.cwd = "/work/repo".into();
    typed(&mut app, "add a dark mode");
    let sent = openchef_api::ChatSent {
        conversation: conversation(4, "add a dark mode"),
        message: said(10, 4, "user", "add a dark mode"),
    };
    assert_eq!(
        app.update(Msg::ChatSent(Box::new(sent))),
        [Cmd::ChatWatch(4)]
    );
    // The watch's history repeats the user's message; another conversation's is stale.
    app.update(Msg::Chat(Box::new(openchef_api::ChatWire {
        conversation: conversation(4, "add a dark mode"),
        messages: vec![said(10, 4, "user", "add a dark mode")],
    })));
    app.update(Msg::ChatMessage(Box::new(said(12, 9, "chef", "elsewhere"))));
    let mut plan = said(
        11,
        4,
        "chef",
        "I planned it in two steps: codex builds the toggle, opus reviews it. Shall I start?",
    );
    plan.tasks = vec![A.into()];
    app.update(Msg::ChatMessage(Box::new(plan)));
    assert_eq!(app.chat.messages.len(), 2);
    assert_eq!(
        typed(&mut app, "başla"),
        [Cmd::ChatSend {
            dir: "/work/repo".into(),
            conversation: Some(4),
            text: "başla".into(),
            choices: openchef_api::ChatChoices::default(),
        }],
        "the next message continues it, without a project search"
    );
    insta::assert_snapshot!("chat", screen(&app, 100, 20));

    // Back after a lost connection: the watch starts again.
    let cmds = app.update(Msg::Connected);
    assert!(cmds.contains(&Cmd::ChatWatch(4)), "{cmds:?}");
}

/// R7.O4: the running agents are one line each under the conversation; `tab` moves
/// to them, `enter` opens the board, `esc` goes back step by step.
#[test]
fn the_agent_strip_under_the_conversation() {
    let mut app = with_agents();
    app.cwd = "/work/repo".into();
    app.chat.id = Some(4);
    app.chat.messages = vec![
        said(1, 4, "user", "add rate limiting"),
        said(2, 4, "chef", "Started: three agents are on it."),
    ];
    insta::assert_snapshot!("chat_strip", screen(&app, 120, 24));
    assert_eq!(app.focus, Focus::Agents);
    app.update(key(KeyCode::Down));
    assert_eq!(app.cell, 1);
    app.update(key(KeyCode::Enter));
    assert!(app.board);
    app.update(key(KeyCode::Esc));
    app.update(key(KeyCode::Esc));
    assert_eq!((app.board, app.focus), (false, Focus::Input));
}

/// R7.O4: `/new` leaves the conversation; `/resume` lists the folder's and opens the
/// chosen one; `--continue` reopens the last one once connected.
#[test]
fn new_resume_and_continue() {
    let mut app = connected();
    app.cwd = "/work/repo".into();
    app.chat.id = Some(4);
    app.chat.messages = vec![said(1, 4, "user", "hi")];
    assert_eq!(
        typed(&mut app, "/new"),
        [
            Cmd::ChatUnwatch(4),
            Cmd::ChatList {
                dir: "/work/repo".into(),
                resume: true
            }
        ],
        "a new conversation asks for the home screen's earlier ones"
    );
    assert!(app.chat.id.is_none() && app.chat.messages.is_empty());

    assert_eq!(
        typed(&mut app, "/resume"),
        [Cmd::ChatList {
            dir: "/work/repo".into(),
            resume: true
        }]
    );
    // The daemon answers in order: /new's list feeds the home screen, /resume's opens
    // the box.
    let both = || Msg::Conversations {
        list: vec![
            conversation(4, "add a dark mode"),
            conversation(2, "fix the flaky login test"),
        ],
        resume: true,
    };
    app.update(both());
    assert!(app.modal.is_none());
    app.update(both());
    insta::assert_snapshot!("resume", screen(&app, 100, 16));
    // #704: at 60 columns each row still says when it was spoken in.
    let narrow = screen(&app, 60, 16);
    for title in ["add a dark mode", "fix the flaky login test"] {
        let row = narrow
            .lines()
            .find(|l| l.contains('│') && l.contains(title))
            .unwrap_or_else(|| panic!("{title}:\n{narrow}"));
        assert!(row.contains("2026-12-05 09:30"), "{narrow}");
    }
    app.modal_opened = None;
    app.update(key(KeyCode::Down));
    assert_eq!(app.update(key(KeyCode::Enter)), [Cmd::ChatWatch(2)]);
    assert_eq!(app.chat.id, Some(2));
    assert!(app.modal.is_none());
    app.update(Msg::Conversations {
        list: Vec::new(),
        resume: true,
    });
    assert_eq!(
        app.notice.as_deref(),
        Some("no earlier conversation in this folder")
    );

    let mut app = App {
        cwd: "/work/repo".into(),
        ..App::default()
    };
    app.chat.continue_last = true;
    let cmds = app.update(Msg::Connected);
    assert!(
        cmds.contains(&Cmd::ChatList {
            dir: "/work/repo".into(),
            resume: false
        }),
        "{cmds:?}"
    );
    assert_eq!(
        app.update(Msg::Conversations {
            list: vec![conversation(4, "add a dark mode")],
            resume: false,
        }),
        [Cmd::ChatWatch(4)]
    );
}

/// #422: the header shows the project's name and the conversation's, not the folder's
/// path; the name Chef gives it shows at once; on a narrow terminal the name is cut
/// before the project.
#[test]
fn the_header_names_the_project_and_the_conversation() {
    let mut app = connected();
    app.cwd = "/work/clients/shop".into();
    let header = |app: &App, width: u16| screen(app, width, 20).lines().next().unwrap().to_owned();
    assert!(
        header(&app, 100).contains("◉ OpenChef · shop "),
        "{}",
        header(&app, 100)
    );
    assert!(
        !header(&app, 100).contains("/work"),
        "{}",
        header(&app, 100)
    );

    typed(&mut app, "add a refund when a booking is cancelled");
    let mut c = conversation(4, "add a refund when a booking is cancelled");
    c.project = "shop".into();
    app.update(Msg::ChatSent(Box::new(openchef_api::ChatSent {
        conversation: c,
        message: said(10, 4, "user", "add a refund when a booking is cancelled"),
    })));
    assert!(
        header(&app, 160).contains("◉ OpenChef · shop ▾ · add a refund when a booking"),
        "the title stands in until Chef names it: {}",
        header(&app, 100)
    );
    let mut named = said(11, 4, "chef", "On it.");
    named.name = Some("Refunds on cancel".into());
    app.update(Msg::ChatMessage(Box::new(named)));
    assert!(
        header(&app, 140).contains("◉ OpenChef · shop ▾ · Refunds on cancel"),
        "{}",
        header(&app, 140)
    );
    let narrow = header(&app, 100);
    assert!(
        narrow.contains("· shop ▾ · Refu") && narrow.contains('…'),
        "{narrow}"
    );
}

/// #422: `/resume` lists each conversation by its name (or its title), then how long
/// ago it was spoken in; the folder only when it is not this one. Reopened, its name is
/// in the header.
#[test]
fn resume_lists_names_and_how_long_ago() {
    let mut app = connected();
    app.cwd = "/work/repo".into();
    app.now = Some(time::macros::datetime!(2026-12-05 11:30 UTC));
    let mut named = conversation(4, "add discount codes to the cart");
    named.name = Some("Cart discount codes".into());
    named.project = "repo".into();
    let mut old = conversation(2, "fix the flaky login test");
    old.updated_at = "2026-12-04T08:00:00Z".into();
    let mut other = conversation(1, "tidy the docs");
    other.folder = "/work/other".into();
    other.updated_at = "2026-12-01T08:00:00Z".into();
    typed(&mut app, "/resume");
    app.update(Msg::Conversations {
        list: vec![named.clone(), old, other],
        resume: true,
    });
    let s = screen(&app, 100, 16);
    let row = |text: &str| {
        s.lines()
            .find(|l| l.contains(text))
            .unwrap_or_else(|| panic!("{text}:\n{s}"))
            .to_owned()
    };
    assert!(row("Cart discount codes").contains("2h ago"), "{s}");
    assert!(
        !s.contains("add discount codes"),
        "the name, not the title:\n{s}"
    );
    assert!(row("fix the flaky login test").contains("yesterday"), "{s}");
    assert!(!row("fix the flaky login test").contains("/work"), "{s}");
    assert!(row("tidy the docs").contains("4 days ago"), "{s}");
    assert!(row("tidy the docs").contains("/work/other"), "{s}");
    insta::assert_snapshot!("resume_names", s);

    app.modal_opened = None;
    app.update(key(KeyCode::Enter));
    app.update(Msg::Chat(Box::new(openchef_api::ChatWire {
        conversation: named,
        messages: vec![said(10, 4, "user", "add discount codes to the cart")],
    })));
    let top = screen(&app, 140, 16).lines().next().unwrap().to_owned();
    assert!(top.contains("· repo ▾ · Cart discount codes"), "{top}");
}

/// `--continue` and `/resume` bring back the choices kept with the conversation
/// (`/mode team` was lost on `-c`); a reconnect keeps what the user chose since.
#[test]
fn a_reopened_conversation_brings_back_its_choices() {
    let mut app = App {
        cwd: "/work/repo".into(),
        ..App::default()
    };
    app.chat.continue_last = true;
    app.update(Msg::Connected);
    app.update(Msg::Conversations {
        list: vec![conversation(4, "add a dark mode")],
        resume: false,
    });
    let mut kept = conversation(4, "add a dark mode");
    kept.choices.mode = Some("team".into());
    kept.choices.importance = Some("high".into());
    app.update(Msg::Chat(Box::new(openchef_api::ChatWire {
        conversation: kept.clone(),
        messages: vec![said(1, 4, "user", "hi")],
    })));
    assert_eq!(app.options.mode.as_deref(), Some("team"));
    assert_eq!(app.options.importance.as_deref(), Some("high"));

    // A reconnect's history does not undo a choice made since.
    app.options.mode = Some("isolated".into());
    app.update(Msg::Chat(Box::new(openchef_api::ChatWire {
        conversation: kept,
        messages: Vec::new(),
    })));
    assert_eq!(app.options.mode.as_deref(), Some("isolated"));

    // A conversation that kept none leaves this session's choices.
    app.update(Msg::Conversations {
        list: vec![conversation(2, "fix the flaky login test")],
        resume: false,
    });
    app.update(Msg::Chat(Box::new(openchef_api::ChatWire {
        conversation: conversation(2, "fix the flaky login test"),
        messages: Vec::new(),
    })));
    assert_eq!(app.options.mode.as_deref(), Some("isolated"));
}

/// A transcript keeps the newest `MAX_LINES` lines, so a long-running task does not grow
/// the TUI without limit; `openchef logs` has the whole log (#206).
#[test]
fn a_transcript_keeps_its_newest_lines() {
    use openchef_tui::transcript::{MAX_LINES, Transcript};
    let mut t = Transcript::default();
    for i in 0..MAX_LINES * 2 {
        t.note(&format!("line {i}"));
    }
    assert!(t.len() <= MAX_LINES, "{} lines kept", t.len());
    let last = t.lines().last().unwrap().to_string();
    assert_eq!(last, format!("· line {}", MAX_LINES * 2 - 1));
}

/// #528: where a task runs another model than its agent's own, the attempt line and the
/// request line name what runs, not the agent's configured name.
#[test]
fn events_name_what_runs_not_the_agents_config_name() {
    let id: TaskId = A.parse().unwrap();
    let mut started = Event::new(
        &id,
        time::OffsetDateTime::UNIX_EPOCH,
        EventKind::AttemptStarted,
    );
    started.agent = Some("opus".into());
    started.message = Some("claude · claude-haiku-5-5".into());
    let mut asked = Event::new(
        &id,
        time::OffsetDateTime::UNIX_EPOCH,
        EventKind::ApprovalRequested,
    );
    asked.agent = Some("opus".into());
    let mut req = request(12, "command", "python3 -m unittest", &[]);
    req.runs = Some("claude · claude-haiku-5-5".into());
    asked.approval = Some(req);
    let mut t = openchef_tui::transcript::Transcript::default();
    t.push(&started);
    t.push(&asked);
    let text: Vec<String> = t.lines().iter().map(ToString::to_string).collect();
    assert_eq!(
        text,
        [
            "  agent claude · claude-haiku-5-5",
            "  ? claude · claude-haiku-5-5 asks: Bash python3 -m unittest",
        ]
    );
    // #545: the event line too.
    assert_eq!(
        openchef_tui::footer::happening(&asked, time::UtcOffset::UTC).as_deref(),
        Some(
            format!("00:00 {A} claude · claude-haiku-5-5 asks: Bash python3 -m unittest").as_str()
        )
    );
}

/// An agent, its step and its task stop for one reason: the transcript tells it once.
#[test]
fn a_reason_is_told_once() {
    let id: TaskId = A.parse().unwrap();
    let mut t = openchef_tui::transcript::Transcript::default();
    for (kind, status, why) in [
        (EventKind::AttemptEnded, "failed", "not in the plan"),
        (EventKind::StepFinished, "failed", "not in the plan"),
        (EventKind::TaskStatus, "needs_attention", "not in the plan"),
        (EventKind::TaskStatus, "running", "retried by Chef"),
        (EventKind::AttemptEnded, "failed", "not in the plan"),
        (EventKind::StepFinished, "failed", "no agent left"),
        (EventKind::TaskStatus, "failed", "no agent left"),
    ] {
        let mut e = Event::new(&id, time::OffsetDateTime::UNIX_EPOCH, kind);
        e.agent = Some("qwen-code".into());
        e.step = Some(1);
        e.status = Some(status.into());
        e.message = Some(why.into());
        t.push(&e);
    }
    let text: Vec<String> = t.lines().iter().map(ToString::to_string).collect();
    assert_eq!(
        text,
        [
            "  agent qwen-code stopped: not in the plan",
            "  ✗ step 1 failed",
            "! needs attention",
            "◆ running (retried by Chef)",
            "  agent qwen-code stopped: not in the plan",
            "  ✗ step 1 failed: no agent left",
            "✖ failed",
        ]
    );
}

/// #503: the transcript and the event line say a full pool waits for a free session,
/// and keep "waiting for quota" for a real quota wait.
#[test]
fn a_full_pool_waits_for_a_free_session() {
    let id: TaskId = A.parse().unwrap();
    let wait = |msg: &str| {
        let mut e = Event::new(&id, time::OffsetDateTime::UNIX_EPOCH, EventKind::TaskStatus);
        e.status = Some("waiting_quota".into());
        e.message = Some(msg.into());
        e
    };
    let full = wait("claude is full (1/1 sessions)");
    let quota = wait("claude: 5h limit");
    let mut t = openchef_tui::transcript::Transcript::default();
    t.push(&full);
    t.push(&quota);
    let text: Vec<String> = t.lines().iter().map(ToString::to_string).collect();
    assert_eq!(
        text,
        [
            "⏸ waiting for a free session: claude is full (1/1 sessions)",
            "⏸ waiting for quota: claude: 5h limit"
        ]
    );
    let utc = time::UtcOffset::UTC;
    assert_eq!(
        openchef_tui::footer::happening(&full, utc).as_deref(),
        Some(
            format!("00:00 {A} waiting for a free session: claude is full (1/1 sessions)").as_str()
        )
    );
    assert_eq!(
        openchef_tui::footer::happening(&quota, utc).as_deref(),
        Some(format!("00:00 {A} waiting for quota: claude: 5h limit").as_str())
    );
}

/// A conversation of `n` exchanges, as a resumed one.
fn long_conversation(n: i64) -> App {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    app.update(Msg::ChatSent(Box::new(openchef_api::ChatSent {
        conversation: conversation(4, "a long one"),
        message: said(1, 4, "user", "message 1"),
    })));
    for id in 2..=n {
        app.update(Msg::ChatMessage(Box::new(said(
            id,
            4,
            if id % 2 == 0 { "chef" } else { "user" },
            &format!("message {id}"),
        ))));
    }
    app
}

/// What was said earlier can be read again; a new message returns to the newest.
#[test]
fn the_conversation_scrolls() {
    let mut app = long_conversation(40);
    let newest = screen(&app, 80, 24);
    assert!(newest.contains("message 40"), "{newest}");
    app.update(key(KeyCode::PageUp));
    let up = screen(&app, 80, 24);
    assert!(!up.contains("message 40") && up.contains("pgdn"), "{up}");
    for _ in 0..20 {
        app.update(key(KeyCode::PageUp));
    }
    let top = screen(&app, 80, 24);
    assert!(top.lines().any(|l| l.ends_with("message 1")), "{top}");
    app.update(key(KeyCode::PageDown));
    assert_ne!(screen(&app, 80, 24), top, "the top is not overshot");
    typed(&mut app, "and now?");
    assert_eq!(app.chat.back, 0);
}

/// D-134: the line under the conversation says what Chef does now, also after a first
/// answer in the same turn, and esc stops it; on an idle Chef esc does nothing.
#[test]
fn chef_shows_what_it_does_and_esc_stops_it() {
    let chef = |state: &str, doing: Option<&str>| {
        Msg::Chef(Box::new(openchef_api::ChefWire {
            state: state.into(),
            doing: doing.map(str::to_owned),
            ..Default::default()
        }))
    };
    let mut app = long_conversation(2);
    assert_eq!(app.update(key(KeyCode::Esc)), []);
    app.now = Some(time::OffsetDateTime::UNIX_EPOCH);
    typed(&mut app, "go");
    app.update(Msg::ChatSent(Box::new(openchef_api::ChatSent {
        conversation: conversation(4, "a long one"),
        message: said(3, 4, "user", "go"),
    })));
    app.now = Some(time::OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(125));
    app.update(chef("thinking", Some("editing style.css")));
    let line = "editing style.css… 2m05s · esc stops";
    let shown = screen(&app, 100, 24);
    assert!(shown.contains(line), "{shown}");
    app.update(Msg::ChatMessage(Box::new(said(
        4,
        4,
        "chef",
        "now I test it",
    ))));
    let shown = screen(&app, 100, 24);
    assert!(shown.contains(line), "it works on: {shown}");
    let mut ask = request(1, "command", "npm test", &[]);
    ask.task_id = None;
    ask.conversation = Some(4);
    app.update(Msg::Approvals(vec![ask]));
    app.modal = None;
    let shown = screen(&app, 100, 24);
    let waits = "waits for your answer: /approvals… 2m05s · esc stops";
    assert!(shown.contains(waits), "{shown}");
    app.update(Msg::Approvals(Vec::new()));
    assert_eq!(app.update(key(KeyCode::Esc)), [Cmd::StopChef]);
    app.update(chef("idle", None));
    assert!(!screen(&app, 100, 24).contains("esc stops"));
    assert_eq!(app.update(key(KeyCode::Esc)), []);
}

/// From the message on its way to the answer the user sees that Chef works, whatever
/// the last, older state said.
#[test]
fn chef_is_seen_working_at_once() {
    let chef = |state: &str| {
        Msg::Chef(Box::new(openchef_api::ChefWire {
            state: state.into(),
            ..Default::default()
        }))
    };
    let mut app = long_conversation(2);
    app.update(chef("idle"));
    assert_eq!(app.chef_state(), "idle");
    app.now = Some(time::OffsetDateTime::UNIX_EPOCH);
    typed(&mut app, "go");
    assert_eq!(app.chef_state(), "thinking", "before the daemon has it");
    app.update(Msg::ChatSent(Box::new(openchef_api::ChatSent {
        conversation: conversation(4, "a long one"),
        message: said(3, 4, "user", "go"),
    })));
    app.update(chef("idle"));
    app.now = Some(time::OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(7));
    assert_eq!(app.chef_state(), "thinking", "idle from before the turn");
    let shown = screen(&app, 100, 24);
    assert!(shown.contains("thinking… 7s"), "{shown}");
    // Elif's #239 run: with the daemon down nobody thinks; back, the wait shows again.
    app.update(Msg::Disconnected("the daemon is not running".into()));
    let down = screen(&app, 100, 24);
    assert!(!down.contains("thinking…"), "{down}");
    app.update(Msg::Connected);
    assert!(screen(&app, 100, 24).contains("thinking… 7s"));
    app.update(Msg::ChatMessage(Box::new(said(4, 4, "chef", "done"))));
    assert_eq!(app.chef_state(), "idle");
    // A turn that ends without an answer does not leave it thinking for ever.
    app.update(Msg::ChatSent(Box::new(openchef_api::ChatSent {
        conversation: conversation(4, "a long one"),
        message: said(5, 4, "user", "again"),
    })));
    app.update(chef("thinking"));
    app.update(chef("idle"));
    assert_eq!(app.chef_state(), "idle");
}

/// A message longer than the screen is wide stays whole in view while it is typed.
#[test]
fn a_long_message_wraps_in_the_input() {
    let mut app = connected();
    app.update(Msg::Paste(format!("{} END", "word ".repeat(30))));
    let shown = screen(&app, 80, 24);
    assert!(shown.contains("END"), "{shown}");
    assert_eq!(shown.matches("word").count(), 30, "{shown}");
}

/// The `/` menu leaves the conversation in view and follows the selection.
#[test]
fn the_command_menu_is_a_window() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    app.update(key(KeyCode::Char('/')));
    let shown = screen(&app, 80, 24);
    assert!(
        shown.contains("/new") && !shown.contains("/quit"),
        "{shown}"
    );
    app.update(key(KeyCode::Up));
    let last = screen(&app, 80, 24);
    assert!(last.contains("/quit") && !last.contains("/new"), "{last}");
}

/// `/quota` opens at once; the reading fills it, and does not reopen a closed box.
#[test]
fn quota_opens_at_once() {
    let reading = || {
        Msg::Quota(Box::new(
            serde_json::from_value(json!({"pools": [], "probes": []})).unwrap(),
        ))
    };
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    typed(&mut app, "/quota");
    assert_eq!(app.popup.as_ref().unwrap().lines, ["reading…"]);
    app.update(reading());
    assert_eq!(app.popup.as_ref().unwrap().lines, ["no pools observed yet"]);
    app.update(key(KeyCode::Esc));
    typed(&mut app, "/quota");
    app.update(key(KeyCode::Esc));
    app.update(reading());
    assert!(app.popup.is_none(), "closed before the answer");
}

/// A box's title says how to close it: a short text does not cut it.
#[test]
fn a_small_popup_keeps_its_title() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    typed(&mut app, "/events");
    let shown = screen(&app, 120, 24);
    assert!(shown.contains("events — any key closes"), "{shown}");
}

/// What the command is for, in the agent's words, stands with the command; and a message
/// to Chef brings the conversation back from the board.
#[test]
fn a_request_says_what_it_is_for() {
    let mut app = with_agents();
    let mut asks = request(7, "command", "curl -s https://blog.example", &[]);
    asks.purpose = Some("Check that the page opens".into());
    app.update(Msg::Approvals(vec![asks]));
    let shown = screen(&app, 140, 30);
    assert!(shown.contains("Check that the page opens"), "{shown}");

    let mut app = with_agents();
    app.update(key(KeyCode::Esc));
    typed(&mut app, "/view");
    assert!(app.board);
    typed(&mut app, "evet");
    assert!(!app.board);
}

/// Where `text` is drawn on `app`'s screen: its first column and row.
fn spot(app: &App, text: &str) -> (u16, u16) {
    spot_in(app, text, 120, 24)
}

/// [`spot`] on a terminal of `w` by `h`.
fn spot_in(app: &App, text: &str, w: u16, h: u16) -> (u16, u16) {
    let s = screen(app, w, h);
    s.lines()
        .enumerate()
        .find_map(|(row, line)| {
            line.find(text).map(|at| {
                let column = line[..at].chars().count();
                (u16::try_from(column).unwrap(), u16::try_from(row).unwrap())
            })
        })
        .unwrap_or_else(|| panic!("{text:?} is not on screen:\n{s}"))
}

/// 2026-12-18: the top bar and the line under the input click; each does what its key
/// or command does.
#[test]
fn the_top_bar_and_the_mode_line_click() {
    let mut app = connected();
    let click = |app: &mut App, text: &str| {
        let (column, row) = spot(app, text);
        app.update(Msg::Click(column + 1, row))
    };
    click(&mut app, "Work");
    assert_eq!(app.focus, openchef_tui::app::Focus::List);
    let shown = screen(&app, 120, 24);
    let centre: String = shown
        .lines()
        .filter_map(|l| l.split_once('│').map(|(c, _)| c.to_owned()))
        .collect();
    assert!(
        centre.contains("older but finished") && centre.contains("add rate limiting"),
        "Work lists every task in the centre: {shown}"
    );
    let (column, row) = spot(&app, "older but finished");
    app.update(Msg::Click(column, row));
    assert_eq!(
        app.focus,
        openchef_tui::app::Focus::Task,
        "a row of the list opens its task"
    );
    click(&mut app, "Agents");
    assert!(!app.board, "no agent runs");
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|n| n.contains("no agent is working"))
    );
    click(&mut app, "Chat");
    assert_eq!(app.focus, openchef_tui::app::Focus::Input);

    // `▾` opens a small menu of values with what each means; a click picks one.
    click(&mut app, " ▾   steps in turn");
    assert!(matches!(
        app.modal,
        Some(openchef_tui::app::Modal::Menu {
            row: openchef_tui::quick::Row::Permissions,
            ..
        })
    ));
    let shown = screen(&app, 140, 30);
    assert!(
        shown.contains("What agents may do") && shown.contains("plan"),
        "{shown}"
    );
    let (column, row) = spot(&app, "3. plan");
    app.update(Msg::Click(column, row));
    assert_eq!(app.permissions(), "plan");
    assert!(app.modal.is_none());
    click(&mut app, "steps in turn ▾");
    let (column, row) = spot(&app, "2. in parallel");
    app.update(Msg::Click(column, row));
    assert_eq!(app.mode(), "team");
    app.update(key(KeyCode::Esc));
    // #607: the first click says what it changes, the second one does it.
    assert_eq!(click(&mut app, "Away ○─"), []);
    assert!(screen(&app, 140, 30).contains("Click again to turn it on"));
    assert_eq!(
        click(&mut app, "Away ○─"),
        [Cmd::SetAway(openchef_api::AwayWire {
            on: true,
            sandbox: true
        })]
    );
    assert_eq!(
        click(&mut app, "+ New chat"),
        [Cmd::ChatList {
            dir: String::new(),
            resume: true
        }]
    );
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|n| n.starts_with("new conversation"))
    );
    assert_eq!(app.update(Msg::Click(0, 23)), Vec::new(), "nothing there");
}

/// 2026-12-18: the right column lists only active work (finished tasks of other
/// conversations stay under Work), and a row opens its task.
#[test]
fn the_right_column_shows_active_work_and_a_row_opens_it() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    let shown = screen(&app, 120, 24);
    let side: String = shown
        .lines()
        .filter_map(|l| l.split_once('│').map(|(_, r)| r.to_owned()))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        side.contains("Active") && side.contains("add rate limiting"),
        "{shown}"
    );
    assert!(!side.contains("older but finished"), "{shown}");
    let (column, row) = spot(&app, "add rate limiting");
    app.update(Msg::Click(column + 2, row));
    assert_eq!(app.focus, Focus::Task);
    assert_eq!(app.opened.as_ref().map(|o| o.id.as_str()), Some(A));
}

/// 2026-12-18: the CLIs screen says which CLI works and, for one that cannot, why and
/// what to do; the bottom line asks for a look.
#[test]
fn the_clis_screen_says_why_a_cli_cannot_work() {
    use openchef_config::{Login, Runtime, RuntimeStatus};
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    let cli = |runtime, found, login, problem: Option<&str>| RuntimeStatus {
        runtime,
        binary: runtime.binary().into(),
        found,
        path: None,
        version: found.then(|| "1.0.0".to_owned()),
        login,
        login_detail: None,
        problem: problem.map(str::to_owned),
        confined_only: false,
    };
    app.update(Msg::Clis(Box::new(openchef_tui::clis::Detected {
        native: vec![
            cli(Runtime::Claude, true, Login::LoggedIn, None),
            cli(Runtime::Codex, true, Login::LoggedOut, None),
            cli(Runtime::Cursor, false, Login::Unknown, None),
        ],
        acp: vec![qwen(true)],
        unchecked: None,
        failed: Vec::new(),
    })));
    assert_eq!(app.clis_needing_a_look(), 1, "not installed is no problem");
    let (column, row) = spot(&app, "1 CLI needs a look");
    assert_eq!(
        app.update(Msg::Click(column, row)),
        [Cmd::Clis, Cmd::Quota, Cmd::GetConfig]
    );
    assert!(app.clis_open && app.clis.is_none(), "it checks again");
    app.update(Msg::Clis(Box::new(openchef_tui::clis::Detected {
        native: vec![
            cli(Runtime::Claude, true, Login::LoggedIn, None),
            cli(Runtime::Codex, true, Login::LoggedOut, None),
            cli(Runtime::Cursor, false, Login::Unknown, None),
        ],
        acp: vec![qwen(true)],
        unchecked: None,
        failed: Vec::new(),
    })));
    let shown = screen(&app, 120, 30);
    assert!(
        shown.contains("Claude Code") && shown.contains("Signed in"),
        "{shown}"
    );
    assert!(
        shown.contains("Not signed in") && shown.contains("Not installed"),
        "{shown}"
    );
    assert!(
        shown.contains("Qwen Code"),
        "the registry's agents too: {shown}"
    );
    let (column, row) = spot(&app, "Not signed in");
    app.update(Msg::Click(column, row));
    let shown = screen(&app, 120, 30);
    assert!(shown.contains("Run `codex` once and sign in."), "{shown}");
    app.update(key(KeyCode::Esc));
    assert!(!app.clis_open, "esc closes it");
}

/// #645: on a short terminal the CLIs screen scrolls, by wheel and by keys, so the
/// last CLI and its reason can be read.
#[test]
fn the_clis_screen_scrolls_on_a_short_terminal() {
    use openchef_config::{Login, Runtime, RuntimeStatus};
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    let cli = |runtime| RuntimeStatus {
        runtime,
        binary: runtime.binary().into(),
        found: true,
        path: None,
        version: Some("1.0.0".to_owned()),
        login: Login::LoggedIn,
        login_detail: None,
        problem: None,
        confined_only: false,
    };
    app.clis_open = true;
    app.update(Msg::Clis(Box::new(openchef_tui::clis::Detected {
        native: vec![
            cli(Runtime::Claude),
            cli(Runtime::Codex),
            cli(Runtime::Cursor),
        ],
        acp: vec![qwen(false)],
        unchecked: None,
        failed: Vec::new(),
    })));
    let short = screen(&app, 80, 16);
    assert!(
        short.contains("↓ more") && !short.contains("Qwen Code"),
        "{short}"
    );
    app.update(Msg::Scroll(false));
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    let moved = screen(&app, 80, 16);
    assert!(
        moved.contains("Qwen Code") && moved.contains("↑ more"),
        "{moved}"
    );
    for _ in 0..9 {
        app.update(Msg::Scroll(false));
    }
    assert!(
        screen(&app, 80, 16).contains("Qwen Code"),
        "stops at the last CLI"
    );
    app.update(key(KeyCode::PageUp));
    let top = screen(&app, 80, 16);
    assert!(
        top.contains("Claude Code") && !top.contains("↑ more"),
        "{top}"
    );
}

/// D-131 (user, 2026-12-23: "I do not want agy used now"): space or a click turns a CLI
/// off, the screen says so, a problem of a CLI that is off needs no look, and one no
/// agent runs on has no switch.
#[test]
fn a_cli_is_turned_off_and_on_in_the_clis_screen() {
    let found = || {
        Msg::Clis(Box::new(openchef_tui::clis::Detected {
            native: vec![openchef_config::RuntimeStatus {
                runtime: openchef_config::Runtime::Agy,
                binary: "agy".into(),
                found: true,
                path: None,
                version: Some("1.0.0".to_owned()),
                login: openchef_config::Login::LoggedIn,
                login_detail: None,
                problem: None,
                confined_only: false,
            }],
            acp: vec![qwen(false)],
            unchecked: None,
            failed: Vec::new(),
        }))
    };
    let config = |agy: bool, qwen: Option<bool>| {
        let mut c = office_config();
        let mut add = |cli: &str, on| {
            c.clis.push(openchef_api::CliSwitchWire {
                cli: cli.to_owned(),
                on,
            });
        };
        add("agy", agy);
        if let Some(on) = qwen {
            add("qwen-code", on);
        }
        c
    };
    let saved = |c| Msg::ConfigSaved {
        config: Box::new(c),
        reload: Ok(openchef_api::ReloadWire::default()),
    };
    let switch = |cli: &str, on| {
        [Cmd::SwitchCli(openchef_api::CliSwitchWire {
            cli: cli.to_owned(),
            on,
        })]
    };
    let mut app = connected();
    typed(&mut app, "/clis");
    app.update(found());
    app.update(Msg::Config(Box::new(config(true, None))));
    assert_eq!(app.clis_needing_a_look(), 1, "Qwen Code is not signed in");
    assert_eq!(app.update(key(KeyCode::Char(' '))), switch("agy", false));
    app.update(saved(config(false, None)));
    let said = app.notice.clone().unwrap_or_default();
    assert!(said.starts_with("agy is off"), "{said}");
    let shown = screen(&app, 80, 24);
    assert!(
        shown.contains("Turned off: it gets no work") && shown.contains("[turn on]"),
        "{shown}"
    );
    assert!(!shown.contains("[turn off]"), "Qwen has no agent: {shown}");
    let (column, row) = spot(&app, "[turn on]");
    assert_eq!(app.update(Msg::Click(column, row)), switch("agy", true));
    app.update(saved(config(true, None)));
    assert_eq!(app.notice.as_deref(), Some("agy is on again"));

    app.update(key(KeyCode::Down));
    assert_eq!(app.update(key(KeyCode::Char(' '))), []);
    let said = app.notice.clone().unwrap_or_default();
    assert!(said.contains("not set up"), "{said}");
    app.update(key(KeyCode::Enter));
    assert!(screen(&app, 80, 24).contains("Less ▴"), "enter says why");
    app.update(Msg::Config(Box::new(config(true, Some(false)))));
    assert_eq!(app.clis_needing_a_look(), 0, "it is off");

    app.update(key(KeyCode::Char('h')));
    assert_eq!(
        app.update(key(KeyCode::Char(' '))),
        [],
        "a text keeps space"
    );
    assert_eq!(app.input.text(), "h ");
}

/// Qwen Code as the daemon's handshake found it (#575).
fn qwen(signed_in: bool) -> openchef_config::AcpAgent {
    openchef_config::AcpAgent {
        id: "qwen-code".into(),
        name: "Qwen Code".into(),
        path: std::path::PathBuf::from("/usr/local/bin/qwen"),
        args: vec!["--acp".into()],
        version: Some("0.5.0".into()),
        signed_in,
        models: Vec::new(),
        problem: (!signed_in).then(|| "membership required".to_owned()),
        audio: false,
        image: false,
        confined_only: false,
    }
}

/// #575 item 6: the daemon's handshake says an ACP agent is not signed in, in its own
/// words, before a task goes to it; the bottom line asks for a look.
#[test]
fn the_clis_screen_says_an_acp_agent_is_not_signed_in() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    assert_eq!(
        typed(&mut app, "/clis"),
        [Cmd::Clis, Cmd::Quota, Cmd::GetConfig]
    );
    app.update(Msg::Clis(Box::new(openchef_tui::clis::Detected {
        native: Vec::new(),
        acp: vec![qwen(false)],
        unchecked: None,
        failed: Vec::new(),
    })));
    assert_eq!(app.clis_needing_a_look(), 1);
    let shown = screen(&app, 120, 30);
    assert!(
        shown.contains("Qwen Code") && shown.contains("0.5.0") && shown.contains("Not signed in"),
        "{shown}"
    );
    let (column, row) = spot(&app, "Not signed in");
    app.update(Msg::Click(column, row));
    let shown = screen(&app, 120, 30);
    assert!(
        shown.contains("membership required") && shown.contains("Run `qwen` once and sign in"),
        "{shown}"
    );
}

/// #593, #594: a CLI whose last turn failed for its account says so, in its own words,
/// though its sign-in check passes: a lost login, or a model the plan lacks.
#[test]
fn the_clis_screen_shows_a_turns_account_failure() {
    use openchef_api::CliFailureWire;
    use openchef_config::{Login, Runtime, RuntimeStatus};
    use openchef_runtime::FailureKind;
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    typed(&mut app, "/clis");
    let codex = RuntimeStatus {
        runtime: Runtime::Codex,
        binary: Runtime::Codex.binary().into(),
        found: true,
        path: None,
        version: Some("0.174.0".into()),
        login: Login::LoggedIn,
        login_detail: None,
        problem: None,
        confined_only: false,
    };
    let failure = |cli: &str, model: Option<&str>, kind, message: &str| CliFailureWire {
        cli: cli.into(),
        model: model.map(str::to_owned),
        kind,
        message: message.into(),
    };
    app.update(Msg::Clis(Box::new(openchef_tui::clis::Detected {
        native: vec![codex],
        acp: vec![qwen(true)],
        unchecked: None,
        failed: vec![
            failure(
                "codex",
                None,
                FailureKind::Auth,
                "Your access token could not be refreshed",
            ),
            failure(
                "qwen-code",
                Some("coder-model"),
                FailureKind::NotInPlan,
                "404 This model is unavailable for free",
            ),
        ],
    })));
    assert_eq!(app.clis_needing_a_look(), 2);
    let shown = screen(&app, 120, 30);
    assert!(
        shown.contains("Its sign-in failed on the last turn")
            && shown.contains("Its plan does not include the model coder-model")
            && !shown.contains("Signed in"),
        "{shown}"
    );
    let (column, row) = spot(&app, "Its sign-in failed");
    app.update(Msg::Click(column, row));
    let shown = screen(&app, 120, 30);
    assert!(
        shown.contains("could not be refreshed")
            && shown.contains("Sign in again (run")
            && shown.contains("`codex`), then retry the task"),
        "{shown}"
    );
    // #632: `/model` lists no models for an ACP agent; its own config does.
    let (column, row) = spot(&app, "Its plan does not include");
    app.update(Msg::Click(column, row));
    let shown = screen(&app, 120, 30);
    assert!(
        shown.contains("Set `model` on its agent in")
            && shown.contains("config.toml, or ask Chef for another model")
            && !shown.contains("in /model"),
        "{shown}"
    );
}

/// #575 item 6: a daemon that is down, older or fails leaves the screen usable: the
/// CLIs are checked here, and the screen says the ACP agents' sign-in is not known.
#[test]
fn the_clis_screen_works_without_the_daemons_check() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    typed(&mut app, "/clis");
    let older =
        "The OpenChef service is older than this OpenChef: restart it (openchef daemon stop)";
    assert_eq!(
        app.update(Msg::ClisUnchecked(older.into())),
        [Cmd::ClisHere(older.into())]
    );
    app.update(Msg::Clis(Box::new(openchef_tui::clis::Detected {
        native: Vec::new(),
        acp: vec![qwen(false)],
        unchecked: Some(older.into()),
        failed: Vec::new(),
    })));
    assert_eq!(
        app.clis_needing_a_look(),
        0,
        "an unchecked agent is no problem"
    );
    let shown = screen(&app, 120, 30);
    assert!(
        shown.contains("The OpenChef service is older")
            && shown.contains("checked when it first runs"),
        "{shown}"
    );
    assert!(app.clis_open, "the screen stays open and usable");

    app.update(Msg::Disconnected("gone".into()));
    let (column, row) = spot(&app, "Check again");
    assert_eq!(
        app.update(Msg::Click(column, row)),
        [
            Cmd::ClisHere("The OpenChef service is not running".into()),
            Cmd::Quota
        ]
    );
}

/// 2026-12-18: a box's numbered choice clicks as its number; an agent's row under the
/// conversation opens the board on it, a second click opens it whole.
#[test]
fn box_choices_and_agent_rows_click() {
    use openchef_api::AwayWire;
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    app.update(Msg::Away(AwayWire {
        on: true,
        sandbox: true,
    }));
    typed(&mut app, "back");
    assert!(app.modal.is_some());
    let (column, row) = spot(&app, "Work");
    assert_eq!(app.update(Msg::Click(column, row)), Vec::new());
    assert!(app.modal.is_some(), "what lies behind a box does not click");
    let (column, row) = spot(&app, "1. Yes");
    assert_eq!(
        app.update(Msg::Click(column, row)),
        [Cmd::SetAway(AwayWire {
            on: false,
            sandbox: false
        })]
    );

    let mut app = with_agents();
    app.focus = Focus::Input;
    app.chat.id = Some(4);
    app.chat.messages = vec![said(10, 4, "user", "add rate limiting")];
    let shown = screen(&app, 120, 24);
    let row = shown
        .lines()
        .position(|l| l.contains("working now"))
        .unwrap_or_else(|| panic!("{shown}"));
    let row = u16::try_from(row + 1).unwrap();
    app.update(Msg::Click(4, row));
    assert!(app.board && app.focus == Focus::Agents, "{shown}");
    let board = screen(&app, 120, 24);
    let at = app.cell;
    app.update(Msg::Click(10, 3));
    assert_eq!(app.cell, 0, "{board}");
    if at != 0 {
        let _ = screen(&app, 120, 24);
        app.update(Msg::Click(10, 3));
    }
    assert!(app.zoom, "a second click on the same agent opens it whole");
    let _ = screen(&app, 120, 24);
    let (column, row) = spot(&app, "Stop this task");
    assert_eq!(
        app.update(Msg::Click(column + 1, row)),
        Vec::new(),
        "asks first"
    );
    let (column, row) = spot(&app, "Keep going");
    app.update(Msg::Click(column + 1, row));
    assert!(!app.stop_asked);
    let (column, row) = spot(&app, "Stop this task");
    app.update(Msg::Click(column + 1, row));
    let (column, row) = spot(&app, " Stop    Keep");
    let stopped = app.update(Msg::Click(column + 2, row));
    assert!(
        matches!(stopped.as_slice(), [Cmd::Cancel(_)]),
        "{stopped:?}"
    );
    let _ = screen(&app, 120, 24);
    let (column, row) = spot(&app, "‹ All agents");
    app.update(Msg::Click(column + 2, row));
    assert!(!app.zoom && app.board);
    let _ = screen(&app, 120, 24);
    let (column, row) = spot(&app, "‹ Chat");
    app.update(Msg::Click(column + 2, row));
    assert!(!app.board && app.focus == Focus::Input);
}

/// 2026-12-18 (asked in the demo): `/mode` without a value opens the panel on its row
/// to choose from, instead of an error.
#[test]
fn a_setting_command_without_a_value_opens_the_panel_on_its_row() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    for (command, row) in [
        ("/mode", openchef_tui::quick::Row::Mode),
        ("/permissions", openchef_tui::quick::Row::Permissions),
    ] {
        typed(&mut app, command);
        assert!(
            matches!(&app.modal, Some(openchef_tui::app::Modal::Menu { row: r, .. }) if *r == row),
            "{command}: {:?}",
            app.modal
        );
        app.update(key(KeyCode::Esc));
    }
    typed(&mut app, "/importance");
    let row = match &app.modal {
        Some(openchef_tui::app::Modal::Quick { row, .. }) => *row,
        other => panic!("/importance: {other:?}"),
    };
    assert_eq!(openchef_tui::quick::ROWS[row].label_text(), "Importance");
}

/// 2026-12-18: the home screen offers earlier chats to click, not commands to learn; a
/// folder without any offers none (#704).
#[test]
fn the_home_screen_opens_earlier_chats() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    app.tasks.clear();
    let shown = screen(&app, 120, 30);
    assert!(!shown.contains("/layout tabs"), "{shown}");
    assert!(!shown.contains("chats"), "none to open: {shown}");
    app.earlier = vec![conversation(4, "add a dark mode")];
    let (column, row) = spot(&app, "All chats");
    let cmds = app.update(Msg::Click(column + 1, row));
    assert!(app.modal.is_some() || !cmds.is_empty(), "{shown}");
}

/// 2026-12-18 (mock-up): the home screen lists this folder's latest conversations; a
/// row reopens one.
#[test]
fn the_home_screen_lists_earlier_chats_to_reopen() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    app.tasks.clear();
    app.cwd = "/work/repo".into();
    app.update(key(KeyCode::Char('x')));
    app.update(key(KeyCode::Backspace));
    let cmds = typed(&mut app, "/new");
    assert!(cmds.contains(&Cmd::ChatList {
        dir: "/work/repo".into(),
        resume: true
    }));
    app.update(Msg::Conversations {
        list: vec![
            conversation(4, "add a dark mode"),
            conversation(2, "rename the billing module"),
        ],
        resume: true,
    });
    assert!(app.modal.is_none(), "the home screen's list opens no box");
    let shown = screen(&app, 120, 34);
    assert!(
        shown.contains("Earlier chats") && shown.contains("All chats ›"),
        "{shown}"
    );
    let (column, row) = spot(&app, "rename the billing module");
    assert_eq!(app.update(Msg::Click(column, row)), [Cmd::ChatWatch(2)]);
    assert_eq!(app.chat.id, Some(2));
}

/// #603: a finished task in a project with a web page offers to open it.
#[test]
fn a_finished_page_opens_with_a_click() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = connected();
    app.cwd = dir.path().to_str().unwrap().into();
    typed(&mut app, "a site for my recipes");
    app.update(Msg::ChatSent(Box::new(openchef_api::ChatSent {
        conversation: conversation(4, "a site for my recipes"),
        message: said(10, 4, "user", "a site for my recipes"),
    })));
    let mut m = said(11, 4, "chef", "The site is ready.");
    m.tasks = vec!["bcdfgh2345".into()];
    app.update(Msg::ChatMessage(Box::new(m)));
    let mut t = task("bcdfgh2345", "done", "2026-12-19T10:00:00Z", "site");
    t.repo.clone_from(&app.cwd);
    app.update(Msg::Tasks(vec![t]));
    assert!(!screen(&app, 120, 24).contains("Open page"));
    let page = dir.path().join("index.html");
    std::fs::write(&page, "<p>hi</p>").unwrap();
    screen(&app, 120, 24);
    let (column, row) = spot(&app, "Open page");
    let cmds = app.update(Msg::Click(column + 2, row));
    assert_eq!(cmds, [Cmd::OpenPage(page)]);
}

/// The approved mock-up (2026-12-18): the top bar shows the branch, and the project's
/// name opens the projects worked in, to go to one or to type another folder.
#[test]
fn the_project_menu_goes_to_another_project() {
    let here = tempfile::tempdir().unwrap();
    let there = tempfile::tempdir().unwrap();
    let project = |dir: &std::path::Path, name: &str| openchef_api::ProjectWire {
        path: dir.to_string_lossy().into_owned(),
        name: name.into(),
        ..Default::default()
    };
    let list = vec![
        project(there.path(), "website"),
        project(here.path(), "api"),
    ];
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    app.cwd = here.path().to_string_lossy().into_owned();
    app.update(Msg::FolderKind {
        dir: app.cwd.clone(),
        kind: "git repository".into(),
        branch: Some("main".into()),
    });
    let top = |app: &App, w: u16| screen(app, w, 30).lines().next().unwrap().to_owned();
    assert!(top(&app, 160).contains(" ▾ on main"), "{}", top(&app, 160));
    assert!(!top(&app, 80).contains("on main"), "{}", top(&app, 80));

    screen(&app, 160, 30);
    let (column, row) = spot(&app, "▾ on main");
    let ask = [Cmd::Projects(app.cwd.clone())];
    assert_eq!(app.update(Msg::Click(column, row)), ask);
    app.update(Msg::Projects(list.clone()));
    let shown = screen(&app, 160, 30);
    assert!(
        shown.contains("❯ 2. api     ✓") && shown.contains("3. Open a folder…"),
        "{shown}"
    );
    let (column, row) = spot(&app, "1. website");
    let cmds = app.update(Msg::Click(column, row));
    assert!(app.modal.is_none());
    assert_eq!(app.cwd, there.path().to_string_lossy());
    assert_eq!(app.cwd_branch, None, "the old folder's branch is gone");
    assert!(cmds.contains(&Cmd::FolderKind(app.cwd.clone())), "{cmds:?}");
    assert_eq!(app.chat.id, None, "the old project's conversation is left");

    app.update(Msg::Projects(list));
    app.update(key(KeyCode::Char('3')));
    assert_eq!(app.input.text(), "/cd ");
}

/// Found with the second round of user profiles: after `/cd` to another project the next
/// message still went to the old project's conversation; the daemon refused it and the
/// text was lost under "sending…".
#[test]
fn cd_to_another_project_leaves_its_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let canon = openchef_tui::folders::canonical(dir.path()).unwrap();
    let (shop, site) = (canon.join("shop"), canon.join("site"));
    std::fs::create_dir_all(shop.join("src")).unwrap();
    std::fs::create_dir_all(&site).unwrap();
    let mut app = connected();
    app.cwd = shop.to_string_lossy().into_owned();
    typed(&mut app, "fix the discount");
    let mut c = conversation(4, "fix the discount");
    c.folder = app.cwd.clone();
    app.update(Msg::ChatSent(Box::new(openchef_api::ChatSent {
        conversation: c,
        message: said(10, 4, "user", "fix the discount"),
    })));
    typed(&mut app, "/cd src");
    assert_eq!(
        app.chat.id,
        Some(4),
        "a folder of the same project keeps it"
    );
    let cmds = typed(&mut app, &format!("/cd {}", site.display()));
    assert!(cmds.contains(&Cmd::ChatUnwatch(4)), "{cmds:?}");
    let cmds = typed(&mut app, "add opening hours");
    assert!(
        matches!(&cmds[..], [Cmd::ChatSend { conversation: None, dir, .. }] if *dir == app.cwd),
        "{cmds:?}"
    );

    app.update(Msg::ChatRefused {
        text: "add opening hours".into(),
        why: "the folder is gone".into(),
    });
    assert!(!app.chat.sending, "nothing is on its way");
    assert_eq!(app.input.text(), "add opening hours", "the message is kept");
    assert_eq!(app.notice.as_deref(), Some("the folder is gone"));
}

/// #604: who comes back sees what ended in this folder lately and opens it with a click;
/// other folders' and older work stays out. #607: on a first visit the examples click.
#[test]
fn the_home_screen_shows_what_finished_lately() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    app.tasks.clear();
    app.cwd = "/r/sub".into();
    app.now = Some(time::macros::datetime!(2026-12-19 10:00 UTC));
    screen(&app, 120, 34);
    let (column, row) = spot(&app, "fix the flaky login test");
    app.update(Msg::Click(column, row));
    assert_eq!(app.input.text(), "fix the flaky login test");
    app.input.set("");

    let mut elsewhere = task("bcdfgh2345", "done", "2026-12-19T09:00:00Z", "other folder");
    elsewhere.repo = "/else".into();
    app.tasks = vec![
        task("ccdfgh2345", "done", "2026-12-17T09:00:00Z", "two days old"),
        elsewhere,
        task(
            "dcdfgh2345",
            "needs_attention",
            "2026-12-19T08:00:00Z",
            "add logging",
        ),
        task(
            "fcdfgh2345",
            "done",
            "2026-12-19T09:53:00Z",
            "translate the readme",
        ),
    ];
    let shown = screen(&app, 120, 34);
    let newest = shown.find("✓ translate the readme").expect(&shown);
    let stuck = shown.find("! add logging").expect(&shown);
    assert!(
        newest < stuck && shown.contains("needs you · 2h ago"),
        "{shown}"
    );
    assert!(!shown.contains("two days old") && !shown.contains("› fix the flaky"));
    assert!(!shown.contains("not merged"), "{shown}");
    app.tasks[3].unmerged = true;
    let waits = screen(&app, 120, 34);
    assert!(waits.contains("not merged · 7m ago"), "{waits}");
    // D-137: what a done task left open comes before that.
    app.tasks[3].reason = Some("changed no file".into());
    let nothing = screen(&app, 120, 34);
    assert!(nothing.contains("changed no file · 7m ago"), "{nothing}");
    app.tasks[3].reason = Some("goal not reached: the menu is in English".into());
    let missed = screen(&app, 120, 34);
    assert!(
        missed.contains("! translate the readme") && missed.contains("goal not reached · 7m ago"),
        "{missed}"
    );
    let (column, row) = spot(&app, "translate the readme");
    app.update(Msg::Click(column, row));
    assert_eq!(app.opened.as_ref().unwrap().id, "fcdfgh2345");
}

/// Found in the 2026-12-17 run: a paste while the away box asks was lost. The box
/// steps aside for a paste as it does for a typed letter, and the text lands in the
/// input.
#[test]
fn a_paste_at_the_away_box_lands_in_the_input() {
    use openchef_api::AwayWire;
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    app.update(Msg::Away(AwayWire {
        on: true,
        sandbox: true,
    }));
    typed(&mut app, "back");
    assert!(matches!(app.modal, Some(openchef_tui::Modal::Away { .. })));
    app.modal_opened = None;
    assert_eq!(app.update(Msg::Paste("fix the login".into())), Vec::new());
    assert!(app.modal.is_none(), "the box steps aside");
    assert_eq!(app.input.text(), "fix the login");
}

/// #575 (mock-up): each Chef message has a Copy that puts its whole text, not its
/// wrapped rows, on the clipboard; the user's messages have none.
#[test]
fn a_chef_message_copies_with_a_click() {
    let mut app = connected();
    app.cwd = "/work/repo".into();
    typed(&mut app, "add a dark mode");
    let sent = openchef_api::ChatSent {
        conversation: conversation(4, "add a dark mode"),
        message: said(10, 4, "user", "add a dark mode"),
    };
    app.update(Msg::ChatSent(Box::new(sent)));
    let answer = "Run `npm test` first. Then the toggle goes in the settings page, next to the language picker.";
    app.update(Msg::ChatMessage(Box::new(said(11, 4, "chef", answer))));
    let shown = screen(&app, 120, 24);
    assert_eq!(shown.matches("Copy").count(), 1, "{shown}");
    let (column, row) = spot(&app, "Copy");
    assert_eq!(
        app.update(Msg::Click(column + 1, row)),
        [Cmd::Copy(answer.to_owned())]
    );
    assert_eq!(app.notice, None, "nothing is copied yet (#624)");
    app.update(Msg::Copied("copied Chef's message".into()));
    assert_eq!(app.notice.as_deref(), Some("copied Chef's message"));
}

/// #575 (mock-up): the answers Chef offers under its last question are buttons; a click
/// sends one as the user's message. Once the user has spoken they are gone.
#[test]
fn chef_answers_are_buttons_under_its_last_question() {
    let mut app = connected();
    app.cwd = "/work/repo".into();
    typed(&mut app, "add a dark mode");
    let sent = openchef_api::ChatSent {
        conversation: conversation(4, "add a dark mode"),
        message: said(10, 4, "user", "add a dark mode"),
    };
    app.update(Msg::ChatSent(Box::new(sent)));
    let mut ask = said(
        11,
        4,
        "chef",
        "A toggle in settings, checked by the UI tests. Shall I start?",
    );
    ask.answers = vec!["Evet, başla".into(), "Önce testleri göster".into()];
    app.update(Msg::ChatMessage(Box::new(ask)));
    let shown = screen(&app, 120, 24);
    assert!(
        shown.contains(" Evet, başla ") && shown.contains(" Önce testleri göster "),
        "{shown}"
    );
    let (column, row) = spot(&app, "Önce testleri");
    let cmds = app.update(Msg::Click(column + 2, row));
    let [
        Cmd::ChatSend {
            text, conversation, ..
        },
    ] = cmds.as_slice()
    else {
        panic!("{cmds:?}");
    };
    assert_eq!(
        (text.as_str(), *conversation),
        ("Önce testleri göster", Some(4))
    );
    app.update(Msg::ChatMessage(Box::new(said(
        12,
        4,
        "user",
        "Önce testleri göster",
    ))));
    let shown = screen(&app, 120, 24);
    assert!(!shown.contains(" Evet, başla "), "answered: {shown}");
}

/// #601: the last message about a finished task offers its changes, shown in a box with
/// the patch's colours, and to take them back through Chef.
#[test]
fn a_finished_task_offers_its_changes() {
    let mut app = connected();
    app.cwd = "/work/repo".into();
    typed(&mut app, "add a dark mode");
    let sent = openchef_api::ChatSent {
        conversation: conversation(4, "add a dark mode"),
        message: said(10, 4, "user", "add a dark mode"),
    };
    app.update(Msg::ChatSent(Box::new(sent)));
    for (id, text) in [(11, "Started."), (12, "Done and merged.")] {
        let mut m = said(id, 4, "chef", text);
        m.tasks = vec!["bcdfgh2345".into()];
        app.update(Msg::ChatMessage(Box::new(m)));
    }
    let of = |status| task("bcdfgh2345", status, "2026-12-19T10:00:00Z", "dark mode");
    app.update(Msg::Tasks(vec![of("running")]));
    assert!(!screen(&app, 120, 24).contains(" Changes "));
    app.update(Msg::Tasks(vec![of("done")]));
    let shown = screen(&app, 120, 24);
    assert_eq!(shown.matches(" Changes ").count(), 1, "{shown}");

    let (column, row) = spot(&app, " Changes ");
    let cmds = app.update(Msg::Click(column + 2, row));
    assert_eq!(cmds, [Cmd::Diff("bcdfgh2345".into())]);
    // The same from the keyboard, and any task by its id.
    assert_eq!(typed(&mut app, "/diff"), [Cmd::Diff("bcdfgh2345".into())]);
    assert_eq!(
        typed(&mut app, "/diff k3m9x2q7ab"),
        [Cmd::Diff("k3m9x2q7ab".into())]
    );
    app.update(Msg::Diff(openchef_api::TaskDiff {
        task: "bcdfgh2345".into(),
        patch: "+++ b/a.css\n-\told\n+\u{1b}[31mnew\n".into(),
    }));
    let shown = screen(&app, 120, 24);
    assert!(
        shown.contains("changes of task bcdfgh2345")
            && shown.contains("-    old")
            && shown.contains("+[31mnew"),
        "{shown}"
    );
    app.update(Msg::Click(1, 1));
    let (column, row) = spot(&app, " Undo ");
    let cmds = app.update(Msg::Click(column + 2, row));
    assert!(
        matches!(cmds.as_slice(), [Cmd::ChatSend { text, .. }] if text == "Take back task bcdfgh2345"),
        "{cmds:?}"
    );
}

/// Found live 2026-12-18: the list asked at start and the one asked by New chat both
/// came back; the second opened the `/resume` box over the conversation. Each quiet
/// list feeds the home screen, and `/resume` still opens its box after them.
#[test]
fn the_home_screens_lists_never_open_the_resume_box() {
    let mut app = connected();
    app.cwd = "/work/repo".into();
    let cmds = typed(&mut app, "/new");
    assert!(cmds.contains(&Cmd::ChatList {
        dir: "/work/repo".into(),
        resume: true
    }));
    typed(&mut app, "/resume");
    let list = || Msg::Conversations {
        list: vec![conversation(4, "add a dark mode")],
        resume: true,
    };
    app.update(list());
    assert!(app.modal.is_none(), "New chat's list is the home screen's");
    app.update(list());
    assert!(
        matches!(app.modal, Some(openchef_tui::app::Modal::Resume { .. })),
        "/resume's list opens the box: {:?}",
        app.modal
    );
}

/// #589: at 100 columns the right panel leaves little room; buttons that do not fit go
/// on in the next row, whole and clickable.
#[test]
fn buttons_wrap_instead_of_being_cut() {
    let mut app = connected();
    app.chat.id = Some(4);
    let mut ask = said(11, 4, "chef", "The test fails. What now?");
    ask.answers = vec![
        "Allow test_calc.py edit".into(),
        "New test file instead".into(),
        "Skip the test for now".into(),
    ];
    app.chat.messages = vec![ask];
    app.focus = Focus::Input;
    let (column, row) = spot_in(&app, "Skip the test for now", 100, 30);
    let (_, first) = spot_in(&app, "Allow test_calc.py edit", 100, 30);
    assert_eq!(row, first + 1);
    let cmds = app.update(Msg::Click(column + 20, row));
    assert!(
        matches!(cmds.as_slice(), [Cmd::ChatSend { text, .. }] if text == "Skip the test for now"),
        "{cmds:?}"
    );

    let mut app = with_agents();
    app.board = true;
    app.zoom = true;
    app.stop_asked = true;
    let (column, row) = spot_in(&app, "Keep going", 100, 30);
    app.update(Msg::Click(column + 9, row));
    assert!(!app.stop_asked);
}

/// #590: one click on a card's `Answer ›` opens that agent's request, also when another
/// request waits before it.
#[test]
fn answer_opens_the_cards_request_at_the_first_click() {
    let mut app = with_agents();
    app.board = true;
    let mut other = request(6, "command", "cargo test", &[]);
    other.task_id = None;
    let mut mine = request(7, "file_change", "prisma/refund.sql", &[]);
    mine.agent = "codex".into();
    app.update(Msg::Approvals(vec![other, mine]));
    app.update(key(KeyCode::Esc));
    app.modal = None;
    app.board = true;
    app.zoom = false;
    let (column, row) = spot(&app, "Answer ›");
    app.update(Msg::Click(column + 1, row));
    assert!(
        matches!(
            app.modal,
            Some(openchef_tui::app::Modal::Approvals { index: 1, .. })
        ),
        "{:?}",
        app.modal
    );
    assert!(!app.zoom);
}

/// #591: the wheel scrolls the events box, and a long event goes on in the next row.
#[test]
fn the_events_box_scrolls_with_the_wheel_and_shows_long_events_whole() {
    let mut app = connected();
    app.happenings = (0..30)
        .map(|i| openchef_tui::app::Happening {
            at: time::OffsetDateTime::UNIX_EPOCH,
            line: format!("00:{i:02} {} end{i}", "a long event ".repeat(12)),
        })
        .collect();
    app.update(ctrl('e'));
    let top = screen(&app, 100, 30);
    assert!(top.contains("end29"), "{top}");
    app.update(Msg::Scroll(false));
    assert_eq!(app.popup.as_ref().unwrap().scroll, 3);
    for _ in 0..40 {
        app.update(Msg::Scroll(false));
    }
    let bottom = screen(&app, 100, 30);
    assert!(bottom.contains("end0"), "{bottom}");
    for _ in 0..40 {
        app.update(Msg::Scroll(true));
    }
    assert_eq!(app.popup.as_ref().unwrap().scroll, 0, "and it stays open");
    app.popup = None;
    app.notice = None;
    assert!(screen(&app, 100, 30).contains("All events ›"));
}

/// #626: a TUI opened later shows a task's past events too, in order and each once.
#[test]
fn the_events_box_has_the_past_after_reopening() {
    let mut app = connected();
    let at = |minute: i64, status: &str| {
        let mut e = ev(A, EventKind::ChefAction);
        e.at = time::OffsetDateTime::UNIX_EPOCH + time::Duration::minutes(minute);
        (e.status, e.message) = (Some(status.into()), Some("why".into()));
        e
    };
    app.update(Msg::Event(Box::new(at(5, "cancel"))));
    let past = vec![at(1, "start_task"), at(3, "say"), at(5, "cancel")];
    for _ in 0..2 {
        app.update(Msg::Watched {
            id: A.to_owned(),
            events: past.clone(),
            omitted: 0,
        });
    }
    app.update(ctrl('e'));
    let lines = &app.popup.as_ref().unwrap().lines;
    let starts: Vec<&str> = lines.iter().map(|l| &l[..5]).collect();
    assert_eq!(starts, ["00:05", "00:03", "00:01"], "{lines:?}");

    // A task that stopped before this TUI opened is not followed: the box reads its past.
    let mut app = connected();
    app.update(Msg::Tasks(vec![task(
        A,
        "needs_attention",
        "2026-12-19T10:00:00Z",
        "add a test",
    )]));
    app.watching.clear();
    assert_eq!(app.update(ctrl('e')), [Cmd::Past(A.to_owned())]);
    app.update(Msg::Past(past));
    assert_eq!(app.popup.as_ref().unwrap().lines.len(), 3);
    app.update(key(KeyCode::Esc));
    assert_eq!(app.update(ctrl('e')), [], "read once");
}

/// #628: what the first click on Away says fits whole, also on a narrow screen.
#[test]
fn a_long_notice_wraps_to_its_end() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    for (width, height) in [(60, 20), (100, 30)] {
        app.notice = None;
        let (column, row) = spot_in(&app, "Away", width, height);
        app.update(Msg::Click(column, row));
        let shown = screen(&app, width, height);
        let words = shown.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(words.contains("Click again to turn it on."), "{shown}");
    }
    app.notice = Some("word ".repeat(200));
    let shown = screen(&app, 60, 20);
    assert!(
        shown.contains('…') && shown.contains("talk to Chef"),
        "{shown}"
    );
}

/// #588: the welcome line wraps between words when the right panel takes the room.
#[test]
fn the_welcome_line_wraps_on_a_narrow_screen() {
    let mut app = App::default();
    app.update(Msg::Connected);
    app.update(Msg::Tasks(Vec::new()));
    for (w, h) in [(100, 30), (60, 20)] {
        let s = screen(&app, w, h);
        assert!(s.contains("What should we build?"), "{s}");
        assert!(s.contains("you."), "{s}");
    }
}

/// #592: `/clis` and a named label in the footer lead to the CLIs screen, also before
/// any quota is known.
#[test]
fn the_clis_screen_has_a_command_and_a_label() {
    let mut app = connected();
    assert_eq!(
        typed(&mut app, "/clis"),
        [Cmd::Clis, Cmd::Quota, Cmd::GetConfig]
    );
    assert!(app.clis_open);
    app.clis_open = false;
    let (column, row) = spot(&app, "CLIs ›");
    app.update(Msg::Click(column, row));
    assert!(app.clis_open);
}

/// #707: gold reads 3.3:1 on a light terminal's own background, so gold text alone on
/// a line is bold.
#[test]
fn gold_text_alone_on_a_line_is_bold() {
    // Every gold letter of the row that holds `needle` is bold, and there is one.
    fn bold_on(app: &App, needle: &str) -> bool {
        let mut t = Terminal::new(TestBackend::new(120, 24)).unwrap();
        t.draw(|f| openchef_tui::view::view(app, f)).unwrap();
        let buf = t.backend().buffer();
        let row = (0..24)
            .find(|&y| {
                let line: String = (0..120).map(|x| buf[(x, y)].symbol().to_owned()).collect();
                line.contains(needle)
            })
            .unwrap_or_else(|| panic!("no {needle:?}"));
        // Letters only: a box's gold edge is no text.
        let gold: Vec<_> = (0..120)
            .map(|x| &buf[(x, row)])
            .filter(|c| {
                c.fg == ratatui::style::Color::Indexed(136)
                    && c.symbol().chars().any(char::is_alphanumeric)
            })
            .collect();
        !gold.is_empty()
            && gold
                .iter()
                .all(|c| c.modifier.contains(ratatui::style::Modifier::BOLD))
    }
    let mut app = connected();
    app.cwd = "/r".into(); // task A runs in /r
    typed(&mut app, "/sandbox");
    app.update(sandbox_ok());
    assert!(bold_on(&app, "keep normal mode"));
    app.update(key(KeyCode::Esc));
    typed(&mut app, "/sandbox");
    app.update(Msg::SandboxCheck(Box::new(
        openchef_api::SandboxCheckWire {
            supported: false,
            reason: Some("Landlock is not enabled".into()),
        },
    )));
    assert!(bold_on(&app, "does not work here"));
}

/// Text on a filled surface brings its own colour: the terminal's own text colour is
/// black on a light theme, and the surfaces stay dark (#702).
#[test]
fn text_on_a_surface_has_its_own_colour() {
    let mut app = with_agents();
    app.board = true;
    for (w, h) in [(100, 30), (80, 24)] {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| openchef_tui::view::view(&app, f)).unwrap();
        let reset = ratatui::style::Color::Reset;
        for cell in &t.backend().buffer().content {
            if cell.bg != reset && cell.symbol().trim() != "" {
                assert_ne!(cell.fg, reset, "{:?} on {:?}", cell.symbol(), cell.bg);
            }
        }
    }
}

/// "Stop this task" on an agent, and `/cancel` on the board, stop that agent's task, not
/// one opened earlier that no pane shows any more.
#[test]
fn the_board_stops_the_agent_it_shows() {
    let mut app = with_agents();
    let _ = screen(&app, 120, 24);
    let (column, row) = spot(&app, "Work");
    app.update(Msg::Click(column + 1, row));
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    assert_eq!(app.opened.as_ref().map(|o| o.id.as_str()), Some(B));
    let (column, row) = spot(&app, "Agents");
    app.update(Msg::Click(column + 1, row));
    app.update(key(KeyCode::Enter));
    assert!(app.board && app.zoom);
    let (column, row) = spot(&app, "Stop this task");
    app.update(Msg::Click(column + 1, row));
    let (column, row) = spot(&app, " Stop    Keep");
    assert_eq!(
        app.update(Msg::Click(column + 2, row)),
        [Cmd::Cancel(A.into())]
    );
}

/// A message is answered though the TUI never saw Chef think: it was away for the answer,
/// or its last look at Chef is from the turn before. The wait ends with the next look.
#[test]
fn an_answer_ends_the_wait_without_a_seen_turn() {
    let chef = |state: &str| {
        Msg::Chef(Box::new(openchef_api::ChefWire {
            state: state.into(),
            agent: Some("opus".into()),
            ..openchef_api::ChefWire::default()
        }))
    };
    let ask = |app: &mut App| {
        typed(app, "add a dark mode");
        app.update(Msg::ChatSent(Box::new(openchef_api::ChatSent {
            conversation: conversation(4, "add a dark mode"),
            message: said(10, 4, "user", "add a dark mode"),
        })));
        assert!(app.chat.waiting.is_some());
    };
    let mut app = connected();
    ask(&mut app);
    app.update(chef("idle"));
    assert!(app.chat.waiting.is_some(), "Chef has not begun yet");
    app.update(Msg::Disconnected("gone".into()));
    app.update(Msg::Connected);
    app.update(Msg::Chat(Box::new(openchef_api::ChatWire {
        conversation: conversation(4, "add a dark mode"),
        messages: vec![
            said(10, 4, "user", "add a dark mode"),
            said(11, 4, "chef", "Done."),
        ],
    })));
    app.update(chef("idle"));
    assert!(app.chat.waiting.is_none(), "answered while away");

    let mut app = connected();
    app.update(chef("thinking"));
    ask(&mut app);
    app.update(Msg::ChatMessage(Box::new(said(11, 4, "chef", "Done."))));
    app.update(chef("idle"));
    assert!(app.chat.waiting.is_none(), "answered between two looks");
}

/// D-068: the hold on what Chef allows follows the folder the TUI shows, also after the
/// user or Chef moved to another project.
#[test]
fn moving_to_a_project_watches_its_requests() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = connected();
    app.cwd = "/work/repo".into();
    let cmds = typed(&mut app, &format!("/cd {}", dir.path().display()));
    assert!(
        cmds.contains(&Cmd::WatchApprovals(app.cwd.clone())),
        "{cmds:?}"
    );
}

/// Putting one box aside says nothing about a request Chef still decides: once Chef
/// hands that one over, it opens.
#[test]
fn a_dismissed_box_does_not_hide_what_chef_hands_over_later() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    app.now = Some(t0);
    let users = request(7, "command", "cargo test", &[]);
    let mut chefs = request(8, "command", "cargo publish", &[]);
    chefs.chef = true;
    app.update(Msg::Approvals(vec![users.clone(), chefs.clone()]));
    assert!(app.modal.is_some());
    app.update(ctrl('c'));
    assert!(app.modal.is_none(), "put aside");
    app.now = Some(t0 + time::Duration::seconds(30));
    app.update(Msg::Tick);
    assert!(app.modal.is_none(), "it stays aside");
    chefs.chef = false;
    app.update(Msg::Approvals(vec![users, chefs]));
    app.update(Msg::Tick);
    assert!(app.modal.is_some(), "the other one is new to the user");
    assert!(screen(&app, 120, 30).contains("cargo publish"));
}

/// Esc answers the box in front, not the CLIs screen behind it.
#[test]
fn esc_answers_the_box_over_the_clis_screen() {
    let mut app = connected();
    let t0 = time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
    app.now = Some(t0);
    app.clis_open = true;
    app.update(Msg::Approvals(vec![request(
        7,
        "command",
        "cargo test",
        &[],
    )]));
    assert!(app.modal.is_some());
    app.now = Some(t0 + time::Duration::seconds(5));
    assert_eq!(
        app.update(key(KeyCode::Esc)),
        [decide(7, openchef_api::Verdict::Deny, None)]
    );
    assert!(app.clis_open, "the screen behind it stays");
}

/// Answers in a script with wide characters: a click sends the answer it is on.
#[test]
fn a_click_on_a_wide_answer_sends_that_one() {
    let answers = ["はい、進める", "いいえ、やめる"];
    let clicked = |right: u16| {
        let mut app = connected();
        app.chat.id = Some(4);
        let mut ask = said(11, 4, "chef", "Shall I start?");
        ask.answers = answers.map(String::from).to_vec();
        app.chat.messages = vec![said(10, 4, "user", "add it"), ask];
        let (column, row) = spot(&app, "は");
        let cmds = app.update(Msg::Click(column + right, row));
        let [Cmd::ChatSend { text, .. }] = cmds.as_slice() else {
            panic!("{right}: {cmds:?}");
        };
        text.clone()
    };
    // 12 and 14 columns, one of padding on each side, two between them.
    assert_eq!([clicked(0), clicked(11)], [answers[0], answers[0]]);
    assert_eq!([clicked(16), clicked(29)], [answers[1], answers[1]]);
}

fn memory(enabled: bool) -> openchef_api::MemoryWire {
    let lesson = |id, project: &str, text: &str| openchef_api::LessonWire {
        id,
        project: project.into(),
        task: None,
        text: text.into(),
        created_at: "2026-12-27T10:00:00Z".into(),
    };
    let track = |agent: &str, work: &str, verified, findings| openchef_api::TrackWire {
        agent: agent.into(),
        work: work.into(),
        attempts: 7,
        verified,
        findings,
    };
    openchef_api::MemoryWire {
        enabled,
        lessons: vec![
            lesson(
                4,
                "/work/app",
                "Add the parser: done.\nChecks that passed: `make check`.",
            ),
            lesson(2, "/work/site", "The tests need node 22."),
        ],
        agents: vec![
            track("codex", "bugfix", 6, 2),
            track("codex", "docs", 7, 0),
            track("opus", "bugfix", 7, 1),
        ],
        answers: vec![openchef_api::AnswerWire {
            what: "Bash(npm test:*)".into(),
            allowed: 4,
            denied: 1,
        }],
    }
}

/// #334: `/memory` shows what Chef learned; the selected lesson is shown whole and can be
/// forgotten, and the first row turns the memory off.
#[test]
fn memory_shows_what_chef_learned_and_forgets_it() {
    let mut app = connected();
    app.update(key(KeyCode::Esc));
    assert_eq!(typed(&mut app, "/memory"), [Cmd::GetMemory]);
    assert!(screen(&app, 100, 30).contains("reading Chef's memory…"));
    app.update(Msg::Memory(Box::new(memory(true))));
    app.update(key(KeyCode::Down));
    insta::assert_snapshot!(screen(&app, 100, 30));

    assert_eq!(
        app.update(key(KeyCode::Char('d'))),
        [Cmd::ForgetLesson(4)],
        "the selected one"
    );
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    let mut left = memory(true);
    left.lessons.truncate(1);
    app.update(Msg::Memory(Box::new(left)));
    assert_eq!(
        app.update(key(KeyCode::Char('d'))),
        [Cmd::ForgetLesson(4)],
        "the selection stays on a lesson"
    );

    app.update(key(KeyCode::Up));
    assert_eq!(app.update(key(KeyCode::Char('d'))), []);
    assert_eq!(app.update(key(KeyCode::Char(' '))), [Cmd::SetMemory(false)]);
    app.update(Msg::Memory(Box::new(memory(false))));
    let off = screen(&app, 60, 24);
    assert!(off.contains("Nothing is written or read."), "{off}");
    assert_eq!(app.update(key(KeyCode::Enter)), [Cmd::SetMemory(true)]);

    // An answer that comes after the screen was closed opens nothing.
    app.update(key(KeyCode::Esc));
    app.update(Msg::Memory(Box::new(memory(true))));
    assert!(app.modal.is_none());
}
