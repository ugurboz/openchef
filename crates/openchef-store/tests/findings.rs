//! Review findings (D-038): recording a round, settling open findings, validation.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use openchef_core::{Importance, Kind, Mode, PermissionMode, Task, TaskId, TaskStatus};
use openchef_store::{FindingRow, Store};
use time::macros::datetime;

async fn open() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("state.db")).await.unwrap();
    (dir, store)
}

/// A planning pipeline task in `dir`, created at `now`.
fn pipeline_task(id: &TaskId, dir: &std::path::Path, now: time::OffsetDateTime) -> Task {
    Task {
        id: id.clone(),
        kind: Kind::Pipeline,
        status: TaskStatus::Planning,
        prompt: "p".into(),
        repo_root: dir.to_path_buf(),
        base_commit: None,
        mode: Mode::Isolated,
        backend: openchef_core::Backend::Local,
        importance: Importance::Normal,
        plan_approved_by_user: false,
        conversation: None,
        verify: None,
        agent_pin: None,
        model_pin: None,
        needs: Vec::new(),
        council: false,
        chef_pick: false,
        base_branch: None,
        unattended: false,
        workspace: openchef_core::Workspace::Git,
        permissions: PermissionMode::Manual,
        branch: None,
        worktree: None,
        resume_at: None,
        reason: None,
        created_at: now,
        updated_at: now,
    }
}

#[tokio::test]
async fn findings_record_settle_and_list() {
    let (dir, db) = open().await;
    let now = datetime!(2026-11-28 10:00 UTC);
    let id = TaskId::generate().unwrap();
    db.create_task(pipeline_task(&id, dir.path(), now), Vec::new())
        .await
        .unwrap();
    let row = |f: &str, severity: &str, status: &str| FindingRow {
        id: 0,
        task_id: id.clone(),
        step_index: 1,
        phase: "review".into(),
        round: 1,
        attempt_id: None,
        finding: f.into(),
        severity: severity.into(),
        file: Some("src/a.rs".into()),
        line: Some(3),
        contract: None,
        claim: "c".into(),
        evidence: "e".into(),
        fix: "f".into(),
        status: status.into(),
        note: None,
    };
    db.record_findings(vec![row("F1", "blocker", "open"), row("F2", "nit", "nit")])
        .await
        .unwrap();
    let changed = db
        .settle_findings(
            &id,
            1,
            1,
            vec![("F1".into(), Some("not a bug".into())), ("F2".into(), None)],
            "disputed",
        )
        .await
        .unwrap();
    assert_eq!(changed, 1, "only open findings change");
    let all = db.findings(&id).await.unwrap();
    assert_eq!(
        (all[0].status.as_str(), all[0].note.as_deref()),
        ("disputed", Some("not a bug"))
    );
    assert_eq!(all[1].status, "nit");
    assert!(
        db.record_findings(vec![row("F3", "fatal", "open")])
            .await
            .is_err()
    );
    // An arbiter's verdict moves disputed findings only.
    let ruled = db
        .resettle_findings(
            &id,
            1,
            1,
            vec![
                ("F1".into(), Some("arbiter: the test covers it".into())),
                ("F2".into(), None),
            ],
            "disputed",
            "dismissed",
        )
        .await
        .unwrap();
    assert_eq!(ruled, 1, "F2 is a nit, not disputed");
    let all = db.findings(&id).await.unwrap();
    assert_eq!(
        (all[0].status.as_str(), all[0].note.as_deref()),
        ("dismissed", Some("arbiter: the test covers it"))
    );
    assert!(
        db.resettle_findings(&id, 1, 1, Vec::new(), "disputed", "upheld")
            .await
            .is_err()
    );
    // The plan council's findings live at step 0; an arbiter dismisses findings.
    let mut beyond = row("F4", "major", "open");
    beyond.step_index = 9;
    assert!(
        db.record_findings(vec![beyond]).await.is_err(),
        "steps end at 8 (a plan's 7 and the audit's fix step)"
    );
}

#[tokio::test]
async fn debate_budget_is_spent_up_to_its_limit() {
    let (dir, db) = open().await;
    let now = datetime!(2026-11-28 10:00 UTC);
    let id = TaskId::generate().unwrap();
    let task = Task {
        id: id.clone(),
        kind: Kind::Pipeline,
        status: TaskStatus::Planning,
        prompt: "p".into(),
        repo_root: dir.path().to_path_buf(),
        base_commit: None,
        mode: Mode::Isolated,
        backend: openchef_core::Backend::Local,
        importance: Importance::Normal,
        plan_approved_by_user: false,
        conversation: None,
        verify: None,
        agent_pin: None,
        model_pin: None,
        needs: Vec::new(),
        council: false,
        chef_pick: false,
        base_branch: None,
        unattended: false,
        workspace: openchef_core::Workspace::Git,
        permissions: PermissionMode::Manual,
        branch: None,
        worktree: None,
        resume_at: None,
        reason: None,
        created_at: now,
        updated_at: now,
    };
    db.create_task(task, Vec::new()).await.unwrap();
    assert_eq!(db.debate_turns(&id).await.unwrap(), 0);
    let spent = futures_spend(&db, &id, 3, 5).await;
    assert_eq!(spent, 3, "two callers never both take the last turn");
    assert_eq!(db.debate_turns(&id).await.unwrap(), 3);
    assert!(
        db.spend_debate_turn(&id, 4).await.unwrap(),
        "a raised limit gives more turns"
    );
    assert!(!db.spend_debate_turn(&id, 4).await.unwrap());
    let unknown = TaskId::generate().unwrap();
    assert!(
        db.spend_debate_turn(&unknown, 4)
            .await
            .unwrap_err()
            .is_not_found()
    );
    assert!(db.debate_turns(&unknown).await.unwrap_err().is_not_found());
}

/// Spends `tries` turns at once against `max`; returns how many were granted.
async fn futures_spend(db: &Store, id: &TaskId, max: u32, tries: usize) -> usize {
    let mut handles = Vec::new();
    for _ in 0..tries {
        let (db, id) = (db.clone(), id.clone());
        handles.push(tokio::spawn(
            async move { db.spend_debate_turn(&id, max).await },
        ));
    }
    let mut granted = 0;
    for h in handles {
        if h.await.unwrap().unwrap() {
            granted += 1;
        }
    }
    granted
}

fn step(id: &TaskId, index: u32) -> openchef_core::Step {
    openchef_core::Step {
        task_id: id.clone(),
        index,
        title: format!("step {index}"),
        prompt: "p".into(),
        files: Vec::new(),
        builds_on: Vec::new(),
        cli: None,
        verify: None,
        importance: Importance::High,
        status: openchef_core::StepStatus::Pending,
        retries: 0,
        verified_commit: None,
        updated_at: datetime!(2026-11-30 10:00 UTC),
    }
}

/// A reviewing pipeline of `steps` steps.
async fn reviewing(db: &Store, dir: &std::path::Path, steps: u32) -> TaskId {
    let now = datetime!(2026-11-30 10:00 UTC);
    let id = TaskId::generate().unwrap();
    let task = Task {
        id: id.clone(),
        kind: Kind::Pipeline,
        status: TaskStatus::Planning,
        prompt: "p".into(),
        repo_root: dir.to_path_buf(),
        base_commit: None,
        mode: Mode::Isolated,
        backend: openchef_core::Backend::Local,
        importance: Importance::High,
        plan_approved_by_user: false,
        conversation: None,
        verify: None,
        agent_pin: None,
        model_pin: None,
        needs: Vec::new(),
        council: false,
        chef_pick: false,
        base_branch: None,
        unattended: false,
        workspace: openchef_core::Workspace::Git,
        permissions: PermissionMode::Manual,
        branch: None,
        worktree: None,
        resume_at: None,
        reason: None,
        created_at: now,
        updated_at: now,
    };
    db.create_task(task, Vec::new()).await.unwrap();
    db.set_plan(&id, (1..=steps).map(|i| step(&id, i)).collect())
        .await
        .unwrap();
    let change = openchef_store::TaskChange::default;
    for (from, to) in [
        (TaskStatus::Planning, TaskStatus::AwaitingApproval),
        (TaskStatus::AwaitingApproval, TaskStatus::Running),
        (TaskStatus::Running, TaskStatus::Reviewing),
    ] {
        db.transition_task(&id, from, to, change()).await.unwrap();
    }
    id
}

/// D-042: a reviewing task records its audit once: clean, or fixing with the fix step
/// appended right after the plan, up to an 8th step.
#[tokio::test]
async fn audit_is_recorded_once_with_its_fix_step() {
    let (dir, db) = open().await;
    let full = reviewing(&db, dir.path(), 7).await;
    assert_eq!(db.audit(&full).await.unwrap(), None);
    assert!(
        db.append_audit_step(&full, step(&full, 9))
            .await
            .unwrap_err()
            .is_invalid(),
        "right after the last step"
    );
    let added = db.append_audit_step(&full, step(&full, 8)).await.unwrap();
    assert_eq!(added.index, 8);
    assert_eq!(db.steps(&full).await.unwrap().len(), 8);
    assert_eq!(
        db.audit(&full).await.unwrap(),
        Some(openchef_core::Audit::Fixing)
    );
    assert!(
        db.append_audit_step(&full, step(&full, 9)).await.is_err(),
        "one audit"
    );
    assert!(db.audit_clean(&full).await.is_err(), "already audited");

    let clean = reviewing(&db, dir.path(), 2).await;
    db.audit_clean(&clean).await.unwrap();
    assert_eq!(
        db.audit(&clean).await.unwrap(),
        Some(openchef_core::Audit::Clean)
    );
    assert!(db.audit_clean(&clean).await.is_err());
    let unknown = TaskId::generate().unwrap();
    assert!(db.audit(&unknown).await.unwrap_err().is_not_found());
}

/// D-042: step 0 holds the council's and the audit's findings, told apart by phase; a
/// step's findings are always `review`.
#[tokio::test]
async fn findings_carry_their_phase() {
    let (dir, db) = open().await;
    let id = reviewing(&db, dir.path(), 1).await;
    let row = |f: &str, step: u32, phase: &str| FindingRow {
        id: 0,
        task_id: id.clone(),
        step_index: step,
        phase: phase.into(),
        round: 1,
        attempt_id: None,
        finding: f.into(),
        severity: "blocker".into(),
        file: Some("src/a.rs".into()),
        line: None,
        contract: None,
        claim: "c".into(),
        evidence: "e".into(),
        fix: "f".into(),
        status: "open".into(),
        note: None,
    };
    for bad in [
        row("X", 0, "review"),
        row("X", 1, "audit"),
        row("X", 0, "plan"),
    ] {
        assert!(db.record_findings(vec![bad]).await.is_err());
    }
    db.record_findings(vec![row("F1", 0, "council"), row("F1", 0, "audit")])
        .await
        .unwrap();
    let phases: Vec<String> = db
        .findings(&id)
        .await
        .unwrap()
        .into_iter()
        .map(|f| f.phase)
        .collect();
    assert_eq!(phases, ["council", "audit"]);
    // Settling the council's F1 leaves the audit's F1 alone.
    let settled = db
        .settle_findings(&id, 0, 1, vec![("F1".into(), None)], "fixed")
        .await
        .unwrap();
    assert_eq!(settled, 1);
    let audit = db.findings(&id).await.unwrap().pop().unwrap();
    assert_eq!(
        (audit.phase.as_str(), audit.status.as_str()),
        ("audit", "open")
    );
}
