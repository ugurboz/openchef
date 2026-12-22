//! `openchef chat "…"` (R7.O6): one message to Chef in the folder's latest
//! conversation, then Chef's answer.

use std::io::Write;

use anyhow::Context;
use openchef_api::{
    ChatGetParams, ChatListParams, ChatSendParams, Client, MessageWire, NOTIFY_CHAT_MESSAGE,
    friendly,
};
use openchef_config::Paths;

use crate::cli::ChatArgs;
use crate::commands::daemon::{client_runtime, report};
use crate::commands::tasks::connect;
use crate::{Deps, exit};

pub(crate) fn run(
    out: &mut dyn Write,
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
        let answer = exchange(&mut c, &dir.to_string_lossy(), text).await;
        c.close();
        match answer? {
            Some(m) => report(out, args.json, &m, &m.text)?,
            None => writeln!(out, "detached; Chef's answer will be in the conversation")?,
        }
        Ok(exit::OK)
    })
}

/// Sends `text` to `dir`'s latest conversation (a new one if it has none) and waits
/// for Chef's next message there; `None` when Ctrl-C detaches.
async fn exchange(c: &mut Client, dir: &str, text: String) -> anyhow::Result<Option<MessageWire>> {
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
    let conversation = sent.conversation.id;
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
    if let Some(m) = seen.messages.into_iter().find(|m| answer(m)) {
        return Ok(Some(m));
    }
    loop {
        let note = tokio::select! {
            n = c.notification() => n,
            _ = tokio::signal::ctrl_c() => return Ok(None),
        };
        let Some(n) = note else {
            anyhow::bail!("the daemon closed the connection before Chef answered");
        };
        if n.method != NOTIFY_CHAT_MESSAGE {
            continue; // notifications of later API versions
        }
        let m: MessageWire = serde_json::from_value(n.params).context("decode message")?;
        if m.conversation != conversation || !answer(&m) {
            continue;
        }
        if m.more {
            // Not the answer: on stderr, so a script's output stays the answer alone.
            writeln!(std::io::stderr(), "{}", m.text)?;
            continue;
        }
        return Ok(Some(m));
    }
}
