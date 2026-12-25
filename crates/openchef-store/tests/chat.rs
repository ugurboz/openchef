//! Conversations and messages (R7.O1, D-059).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use openchef_store::{Error, OpenOptions, Role, Store};
use time::OffsetDateTime;

/// A clock that moves one second per reading, so `updated_at` orders.
async fn store(dir: &tempfile::TempDir) -> Store {
    let tick = Arc::new(AtomicI64::new(1_700_000_000));
    Store::open_with(
        &dir.path().join("state.db"),
        OpenOptions {
            migrations: None,
            clock: Some(Arc::new(move || {
                OffsetDateTime::from_unix_timestamp(tick.fetch_add(1, Ordering::SeqCst)).unwrap()
            })),
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn messages_are_kept_in_order_with_their_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir).await;
    let c = s
        .create_conversation(Path::new("/p/a"), "fix the login")
        .await
        .unwrap();
    s.add_message(c.id, Role::User, "fix the login", vec![])
        .await
        .unwrap();
    let said = s
        .add_message(c.id, Role::Chef, "plan ready", vec!["t-1".into()])
        .await
        .unwrap();
    let all = s.messages(c.id, 100).await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].role, Role::User);
    assert_eq!(all[1], said);
    assert_eq!(all[1].tasks, vec!["t-1".to_owned()]);
    // The newest messages, still oldest first.
    let last = s.messages(c.id, 1).await.unwrap();
    assert_eq!(last, vec![said]);
    s.close().await.unwrap();
}

#[tokio::test]
async fn conversations_list_per_folder_last_spoken_first() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir).await;
    let first = s
        .create_conversation(Path::new("/p/a"), "one")
        .await
        .unwrap();
    let second = s
        .create_conversation(Path::new("/p/a"), "two")
        .await
        .unwrap();
    let _other = s
        .create_conversation(Path::new("/p/b"), "elsewhere")
        .await
        .unwrap();
    s.add_message(first.id, Role::User, "again", vec![])
        .await
        .unwrap();
    let ids: Vec<i64> = s
        .conversations(Path::new("/p/a"), 10)
        .await
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(ids, vec![first.id, second.id]);
    assert_eq!(
        s.conversations(Path::new("/p/a"), 1).await.unwrap().len(),
        1
    );
    assert_eq!(s.conversation(second.id).await.unwrap(), second);
    s.close().await.unwrap();
}

/// A Windows folder that becomes a repository is spelled git's way from then on; its
/// conversations stay, and it is remembered once.
#[cfg(windows)]
#[tokio::test]
async fn a_folder_keeps_its_conversations_when_it_becomes_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir).await;
    let mut ids = Vec::new();
    for folder in [r"C:\p\a", "C:/p/a"] {
        let c = s.create_conversation(Path::new(folder), "t").await.unwrap();
        s.add_message(c.id, Role::User, "hi", vec![]).await.unwrap();
        ids.insert(0, c.id);
    }
    for folder in [r"C:\p\a", "C:/p/a"] {
        let found = s.conversations(Path::new(folder), 10).await.unwrap();
        assert_eq!(found.iter().map(|c| c.id).collect::<Vec<_>>(), ids);
    }
    let folders = s.folders(10).await.unwrap();
    assert_eq!(folders.len(), 1, "{folders:?}");
    assert_eq!(folders[0].path.to_str(), Some("C:/p/a"));
    s.close().await.unwrap();
}

#[tokio::test]
async fn an_unknown_conversation_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir).await;
    assert!(matches!(s.conversation(42).await, Err(Error::NotFound(_))));
    assert!(matches!(
        s.add_message(42, Role::User, "hi", vec![]).await,
        Err(Error::NotFound(_))
    ));
    s.close().await.unwrap();
}

/// #629: only Chef's latest question about a task is open, until the user writes in its
/// conversation.
#[tokio::test]
async fn a_question_about_a_task_is_open_until_the_user_writes_there() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir).await;
    let a = s.create_conversation(Path::new("/p"), "a").await.unwrap();
    let b = s.create_conversation(Path::new("/p"), "b").await.unwrap();
    let ask = |c: i64, text: &'static str| {
        s.add_message_with(
            c,
            Role::Chef,
            text,
            vec!["t-1".into()],
            vec!["yes".into(), "no".into()],
            false,
        )
    };
    let first = ask(a.id, "first?").await.unwrap();
    s.add_message(a.id, Role::Chef, "still waiting", vec!["t-1".into()])
        .await
        .unwrap();
    s.add_message(b.id, Role::User, "hello", vec![])
        .await
        .unwrap();
    assert_eq!(s.open_question("t-1").await.unwrap(), Some(first));
    assert_eq!(s.open_question("t-10").await.unwrap(), None);
    // Asked again elsewhere and answered there: the older question is settled too.
    let second = ask(b.id, "second?").await.unwrap();
    assert_eq!(s.open_question("t-1").await.unwrap(), Some(second));
    s.add_message(b.id, Role::User, "yes", vec![])
        .await
        .unwrap();
    assert_eq!(s.open_question("t-1").await.unwrap(), None);
    // Questions without answers to pick from count; a link's or a command's `?` does not.
    for (text, asks) in [
        ("Which colour? And which font?\nBoth are free.", true),
        ("Hangi testi kullanayım?", true),
        ("See http://localhost:3000/a?b=1, all done.", false),
        ("Done: `ls a?` shows it.", false),
    ] {
        s.add_message(b.id, Role::User, "go on", vec![])
            .await
            .unwrap();
        s.add_message(b.id, Role::Chef, text, vec!["t-1".into()])
            .await
            .unwrap();
        assert_eq!(
            s.open_question("t-1").await.unwrap().is_some(),
            asks,
            "{text}"
        );
    }
    s.close().await.unwrap();
}

#[tokio::test]
async fn messages_chef_has_not_answered() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir).await;
    let mut ids = Vec::new();
    for folder in ["/p/a", "/p/b"] {
        let c = s.create_conversation(Path::new(folder), "t").await.unwrap();
        ids.push(c.id);
        s.add_message(c.id, Role::User, "first", vec![])
            .await
            .unwrap();
    }
    s.add_message(ids[0], Role::Chef, "done", vec![])
        .await
        .unwrap();
    let late = s
        .add_message(ids[0], Role::User, "and this", vec![])
        .await
        .unwrap();
    // OpenChef's own line ("no agent has quota, I answer then") is no answer.
    let wait = "I continue at 15:00";
    let _line = s
        .add_message_with(ids[0], Role::Chef, wait, vec![], vec![], true)
        .await
        .unwrap();
    let left = s
        .unanswered(time::OffsetDateTime::UNIX_EPOCH)
        .await
        .unwrap();
    let texts: Vec<_> = left
        .iter()
        .map(|(c, m)| (c.folder.to_str().unwrap(), m.text.as_str()))
        .collect();
    assert_eq!(texts, [("/p/b", "first"), ("/p/a", "and this")]);
    let after = late.at + time::Duration::seconds(1);
    assert_eq!(s.unanswered(after).await.unwrap(), []);
    s.close().await.unwrap();
}

#[tokio::test]
async fn a_task_is_presented_by_chefs_latest_message_about_it() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir).await;
    let c = s
        .create_conversation(Path::new("/p/a"), "plan")
        .await
        .unwrap();
    assert_eq!(s.presented("t-1").await.unwrap(), None);
    s.add_message(c.id, Role::Chef, "first plan", vec!["t-1".into()])
        .await
        .unwrap();
    // A user message naming the task is not a presentation.
    s.add_message(c.id, Role::User, "ok", vec!["t-1".into()])
        .await
        .unwrap();
    let second = s
        .add_message(
            c.id,
            Role::Chef,
            "revised plan",
            vec!["t-2".into(), "t-1".into()],
        )
        .await
        .unwrap();
    s.add_message(c.id, Role::Chef, "other task", vec!["t-10".into()])
        .await
        .unwrap();
    assert_eq!(s.presented("t-1").await.unwrap(), Some(second.clone()));
    assert_eq!(s.message(second.id).await.unwrap(), second);
    assert!(matches!(s.message(999).await, Err(Error::NotFound(_))));
    s.close().await.unwrap();
}

#[tokio::test]
async fn a_conversation_keeps_the_users_choices() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir).await;
    let c = s
        .create_conversation(Path::new("/p/a"), "hi")
        .await
        .unwrap();
    assert_eq!(c.choices, "{}");
    s.set_conversation_choices(c.id, r#"{"mode":"team"}"#)
        .await
        .unwrap();
    assert_eq!(
        s.conversation(c.id).await.unwrap().choices,
        r#"{"mode":"team"}"#
    );
    assert!(matches!(
        s.set_conversation_choices(999, "{}").await,
        Err(Error::NotFound(_))
    ));
    s.close().await.unwrap();
}

/// #422: a conversation starts without a name; Chef names it, and may rename it.
#[tokio::test]
async fn a_conversation_takes_the_name_chef_gives_it() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir).await;
    let c = s
        .create_conversation(Path::new("/p/a"), "add a discount code to the cart")
        .await
        .unwrap();
    assert_eq!(c.name, None);
    s.set_conversation_name(c.id, "Cart discount codes")
        .await
        .unwrap();
    s.set_conversation_name(c.id, "Cart discounts and shipping")
        .await
        .unwrap();
    let got = s.conversation(c.id).await.unwrap();
    assert_eq!(got.name.as_deref(), Some("Cart discounts and shipping"));
    assert_eq!(
        got.title, "add a discount code to the cart",
        "the title stays"
    );
    assert_eq!(
        s.conversations(Path::new("/p/a"), 10).await.unwrap()[0].name,
        got.name
    );
    assert!(matches!(
        s.set_conversation_name(999, "x").await,
        Err(Error::NotFound(_))
    ));
    s.close().await.unwrap();
}

/// D-089: Chef's own request belongs to a conversation, not a task; it lists, is
/// settled like a task's and goes with its conversation.
#[tokio::test]
async fn a_conversation_holds_chefs_own_requests() {
    use openchef_core::{ApprovalKind, ApprovalStatus};
    use openchef_store::{ApprovalFilter, NewApproval};
    let dir = tempfile::tempdir().unwrap();
    let s = store(&dir).await;
    let c = s
        .create_conversation(Path::new("/p/a"), "look at the build")
        .await
        .unwrap();
    let new = |task: Option<openchef_core::TaskId>, conversation: Option<i64>| NewApproval {
        task_id: task,
        conversation,
        agent: "Chef".into(),
        kind: ApprovalKind::Command,
        tool: Some("Bash".into()),
        summary: "cargo publish".into(),
        options: Vec::new(),
        request: None,
        expires_at: None,
        chef: false,
    };
    let asked = s.create_approval(new(None, Some(c.id))).await.unwrap();
    assert_eq!(
        (asked.task_id.clone(), asked.conversation),
        (None, Some(c.id))
    );
    let pending = s
        .approvals(ApprovalFilter {
            pending: true,
            ..ApprovalFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(pending, vec![asked.clone()]);
    let r = s.create_approval(new(None, None)).await;
    assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
    let r = s.create_approval(new(None, Some(c.id + 99))).await;
    assert!(r.is_err(), "an unknown conversation: {r:?}");
    let decision = openchef_core::Decision {
        status: ApprovalStatus::Allowed,
        answer: None,
        decided_by: openchef_core::DecidedBy::User,
    };
    // D-136: what Chef settled itself while the user was away is on record too; only a
    // task's request can wait for them.
    let recorded = s
        .record_approval(new(None, Some(c.id)), decision.clone(), None)
        .await
        .unwrap();
    assert_eq!(
        (recorded.status, recorded.conversation),
        (ApprovalStatus::Allowed, Some(c.id))
    );
    let waits = openchef_core::Decision {
        status: ApprovalStatus::Deferred,
        decided_by: openchef_core::DecidedBy::Unattended,
        ..decision.clone()
    };
    let r = s.record_approval(new(None, Some(c.id)), waits, None).await;
    assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
    let settled = s.decide_approval(asked.id, decision).await.unwrap();
    assert_eq!(settled.status, ApprovalStatus::Allowed);
    assert_eq!(settled.conversation, Some(c.id));
    s.close().await.unwrap();
}
