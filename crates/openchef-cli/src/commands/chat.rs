//! `openchef chat "…"` (R7.O6): one message to Chef in the folder's latest
//! conversation, then Chef's answer.

use std::io::Write;
use std::time::Duration;

use anyhow::Context;
use openchef_api::{
    ApprovalListParams, ChatGetParams, ChatListParams, ChatSendParams, Client, MessageWire,
    NOTIFY_CHAT_MESSAGE, friendly,
};
use openchef_config::Paths;

use crate::cli::ChatArgs;
use crate::commands::daemon::{client_runtime, report};
use crate::commands::tasks::connect;
use crate::{Deps, exit};

/// How often Chef's state is read: whether it waits for the user, and whether it still
/// works after its first message.
const LOOK: Duration = Duration::from_millis(300);

pub(crate) fn run(
    out: &mut dyn Write,
    err: &mut dyn Write,
    deps: &Deps,
    paths: &Paths,
    args: &ChatArgs,
) -> anyhow::Result<i32> {
    let dir = match &deps.cwd {
        Some(d) => d.clone(),
        None => std::env::current_dir().context("current directory")?,
    };
    let dir = std::path::absolute(&dir).context("current directory")?;
    let text = args.text.join(" ");
    if text.trim().is_empty() {
        anyhow::bail!("say something: openchef chat \"…\"");
    }
    client_runtime()?.block_on(async {
        let mut c = connect(Some(deps), paths).await?;
        let mut first = true;
        let mut said = |m: &MessageWire| -> anyhow::Result<()> {
            // One document for `--json`: Chef's last message.
            if !args.json {
                if !std::mem::take(&mut first) {
                    writeln!(out)?;
                }
                writeln!(out, "{}", m.text)?;
                out.flush()?;
            }
            Ok(())
        };
        let answer = exchange(&mut c, &dir.to_string_lossy(), text, &mut said, err).await;
        c.close();
        match answer? {
            Some(m) if args.json => report(out, true, &m, &m.text)?,
            Some(_) => {}
            None => writeln!(out, "detached; Chef's answer will be in the conversation")?,
        }
        Ok(exit::OK)
    })
}

/// Sends `text` to `dir`'s latest conversation (a new one if it has none) and gives
/// each message of Chef's answer to `said` until Chef's turn ends; the last of them, or
/// `None` when Ctrl-C detaches.
async fn exchange(
    c: &mut Client,
    dir: &str,
    text: String,
    said: &mut dyn FnMut(&MessageWire) -> anyhow::Result<()>,
    err: &mut dyn Write,
) -> anyhow::Result<Option<MessageWire>> {
    let api = |e: openchef_api::Error| anyhow::anyhow!(friendly(&e));
    let latest = c
        .chat_list(&ChatListParams {
            dir: dir.to_owned(),
            limit: Some(1),
        })
        .await
        .map_err(api)?;
    let sent = c
        .chat_send(&ChatSendParams {
            dir: dir.to_owned(),
            conversation: latest.conversations.first().map(|v| v.id),
            text,
        })
        .await
        .map_err(api)?;
    let mut conversation = sent.conversation.id;
    let after = sent.message.id;
    // Watched after the send: an answer that came first is in the watch's history.
    let seen = c
        .chat_watch(&ChatGetParams {
            id: conversation,
            limit: None,
        })
        .await
        .map_err(api)?;
    let answer = |m: &MessageWire| m.role == "chef" && m.id > after;
    let mut last: Option<MessageWire> = None;
    let mut history: std::collections::VecDeque<MessageWire> = seen.messages.into();
    // Chef's turns when it first answered: one more means that turn is over.
    let mut turns = None;
    let mut told = std::collections::BTreeSet::new();
    loop {
        if let Some(m) = history.pop_front() {
            if m.conversation != conversation || !answer(&m) {
                continue;
            }
            if let Some(to) = &m.moved_to {
                // Chef moved the work to another project (D-089): its answer comes
                // from the conversation there (#704).
                writeln!(err, "{}", m.text)?;
                conversation = to.conversation;
                let seen = c
                    .chat_watch(&ChatGetParams {
                        id: conversation,
                        limit: None,
                    })
                    .await
                    .map_err(api)?;
                history.extend(seen.messages);
                continue;
            }
            said(&m)?;
            last = Some(m);
            continue;
        }
        let note = tokio::select! {
            biased;
            n = c.notification() => n,
            _ = tokio::signal::ctrl_c() => return Ok(None),
            () = tokio::time::sleep(LOOK) => {
                say_what_waits(c, conversation, &mut told, err).await?;
                if last.is_none() {
                    continue;
                }
                // A daemon that cannot say how Chef is has given all the answer it has.
                let over = c.chef().await.map_or(true, |chef| {
                    chef.state != "thinking" || *turns.get_or_insert(chef.turns) != chef.turns
                });
                if over {
                    return Ok(last);
                }
                continue;
            }
        };
        let Some(n) = note else {
            anyhow::ensure!(
                last.is_some(),
                "the daemon closed the connection before Chef answered"
            );
            return Ok(last);
        };
        if n.method != NOTIFY_CHAT_MESSAGE {
            continue; // notifications of later API versions
        }
        let m: MessageWire = serde_json::from_value(n.params).context("decode message")?;
        if m.moved_to.is_some() {
            history.push_back(m);
            continue;
        }
        if m.conversation != conversation || !answer(&m) {
            continue;
        }
        if m.more {
            // Not the answer: on stderr, so a script's output stays the answer alone.
            writeln!(err, "{}", m.text)?;
            continue;
        }
        said(&m)?;
        last = Some(m);
    }
}

/// Says once, on stderr, each request of Chef's own that waits for the user in
/// `conversation`: without it the command looks hung.
async fn say_what_waits(
    c: &Client,
    conversation: i64,
    told: &mut std::collections::BTreeSet<i64>,
    err: &mut dyn Write,
) -> anyhow::Result<()> {
    // The answer matters more than this line: a daemon that cannot say is not asked again
    // before the next look.
    let Ok(waiting) = c.approvals(&ApprovalListParams::default()).await else {
        return Ok(());
    };
    for a in waiting {
        if a.conversation == Some(conversation) && !a.chef && told.insert(a.id) {
            writeln!(err, "{}", crate::render::waits(&a))?;
            err.flush()?;
        }
    }
    Ok(())
}
