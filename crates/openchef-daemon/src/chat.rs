//! The office's conversation API (R7.O1, D-059): `chat/send`, `chat/list`, `chat/get`
//! and watches that forward a conversation's new messages to the connection. What the
//! user says is recorded first, then handed to Chef as its top-priority trigger.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use openchef_api::{
    ChatGetParams, ChatListParams, ChatSendParams, ChatSent, ChatWatchEnded, ChatWire,
    ConversationWire, ConversationsWire, DEFAULT_MESSAGES, METHOD_CHAT_GET, METHOD_CHAT_LIST,
    METHOD_CHAT_SEND, METHOD_CHAT_UNWATCH, METHOD_CHAT_WATCH, MessageWire, NOTIFY_CHAT_MESSAGE,
    NOTIFY_CHAT_WATCH_ENDED,
};
use openchef_engine::service::Service;
use openchef_runtime::BoxFuture;
use openchef_runtime::linerpc::RpcError;
use openchef_store::{ConversationRow, MessageRow};
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::tasks::{decode, decode_required, encode, rpc_err};
use crate::{Conn, Method};

/// How many new messages a slow viewer may miss before its watch ends (it is told,
/// [`NOTIFY_CHAT_WATCH_ENDED`]); it can watch again, the store has everything.
const LIVE_BUFFER: usize = 256;
/// `chat/list`'s default.
const DEFAULT_CONVERSATIONS: u32 = 50;

/// A message the user said to Chef (R7.O1): Chef's top-priority trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    /// The conversation.
    pub conversation: i64,
    /// Its project folder.
    pub folder: String,
    /// What the user said.
    pub text: String,
}

/// Hands what the user said to Chef (the daemon wires Chef's actor).
pub type OnSaid = Arc<dyn Fn(Said) -> BoxFuture<'static, ()> + Send + Sync>;

/// One live watch: a connection following a conversation.
type WatchKey = (u64, i64);

/// The watches in progress. A small leaf value, never held across `.await` (D-030).
#[derive(Default)]
struct Watches {
    next: u64,
    /// Each watch's generation and the token that ends its forwarder.
    live: HashMap<WatchKey, (u64, CancellationToken)>,
}

/// The conversations and their live stream, shared by the chat methods and Chef's
/// `say` (R7.O2): whoever records a message shows it to the conversation's watchers.
#[derive(Clone)]
pub struct Chat {
    service: Service,
    live: broadcast::Sender<MessageWire>,
}

impl Chat {
    /// The conversations of `service`, with no watcher yet.
    #[must_use]
    pub fn new(service: Service) -> Self {
        let (live, _) = broadcast::channel(LIVE_BUFFER);
        Self { service, live }
    }

    /// Records what Chef said in `conversation`, about `tasks`, and shows it.
    ///
    /// # Errors
    ///
    /// An empty message, an unknown conversation, store failures.
    pub async fn chef_said(
        &self,
        conversation: i64,
        text: &str,
        tasks: Vec<String>,
    ) -> Result<MessageWire, openchef_engine::service::Error> {
        let msg = self.service.chef_said(conversation, text, tasks).await?;
        let message = message_wire(&msg);
        self.publish(&message);
        Ok(message)
    }

    fn publish(&self, message: &MessageWire) {
        // Nobody watching is fine: the message is in the store.
        let _viewers = self.live.send(message.clone());
    }
}

struct Hub {
    service: Service,
    chat: Chat,
    on_said: OnSaid,
    watches: Mutex<Watches>,
}

/// The conversation methods over `chat`, handing the user's messages to `on_said`.
#[must_use]
pub fn chat_methods(chat: Chat, on_said: OnSaid) -> HashMap<String, Method> {
    let hub = Arc::new(Hub {
        service: chat.service.clone(),
        chat,
        on_said,
        watches: Mutex::new(Watches::default()),
    });
    let mut methods: HashMap<String, Method> = HashMap::new();
    methods.insert(
        METHOD_CHAT_SEND.into(),
        method(&hub, |h, _, p| async move { h.send(p).await }),
    );
    methods.insert(
        METHOD_CHAT_LIST.into(),
        method(&hub, |h, _, p| async move { h.list(p).await }),
    );
    methods.insert(
        METHOD_CHAT_GET.into(),
        method(&hub, |h, _, p| async move {
            let p: ChatGetParams = decode_required(p)?;
            encode(&h.get(&p).await?)
        }),
    );
    methods.insert(
        METHOD_CHAT_WATCH.into(),
        method(&hub, |h, c, p| async move { h.watch(c, p).await }),
    );
    methods.insert(
        METHOD_CHAT_UNWATCH.into(),
        method(&hub, |h, c, p| async move { h.unwatch(&c, p) }),
    );
    methods
}

fn method<F, Fut>(h: &Arc<Hub>, f: F) -> Method
where
    F: Fn(Arc<Hub>, Conn, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, RpcError>> + Send + 'static,
{
    let h = Arc::clone(h);
    let f = Arc::new(f);
    Arc::new(move |conn, params, _cancel| {
        let (h, f) = (Arc::clone(&h), Arc::clone(&f));
        Box::pin(async move { f(h, conn, params).await })
    })
}

impl Hub {
    fn watches(&self) -> MutexGuard<'_, Watches> {
        self.watches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records the user's message, shows it to the conversation's viewers and hands it
    /// to Chef.
    async fn send(&self, params: Value) -> Result<Value, RpcError> {
        let p: ChatSendParams = decode_required(params)?;
        let (conv, msg) = self
            .service
            .user_said(Path::new(&p.dir), p.conversation, &p.text)
            .await
            .map_err(|e| rpc_err(&e))?;
        let message = message_wire(&msg);
        self.chat.publish(&message);
        (self.on_said)(Said {
            conversation: conv.id,
            folder: conv.folder.display().to_string(),
            text: msg.text.clone(),
        })
        .await;
        encode(&ChatSent {
            conversation: conversation_wire(&conv),
            message,
        })
    }

    async fn list(&self, params: Value) -> Result<Value, RpcError> {
        let p: ChatListParams = decode(params)?;
        let rows = self
            .service
            .conversations(Path::new(&p.dir), p.limit.unwrap_or(DEFAULT_CONVERSATIONS))
            .await
            .map_err(|e| rpc_err(&e))?;
        encode(&ConversationsWire {
            conversations: rows.iter().map(conversation_wire).collect(),
        })
    }

    async fn get(&self, p: &ChatGetParams) -> Result<ChatWire, RpcError> {
        let (conv, messages) = self
            .service
            .conversation(p.id, p.limit.unwrap_or(DEFAULT_MESSAGES))
            .await
            .map_err(|e| rpc_err(&e))?;
        Ok(ChatWire {
            conversation: conversation_wire(&conv),
            messages: messages.iter().map(message_wire).collect(),
        })
    }

    /// The conversation as `chat/get` gives it, then its new messages as notifications
    /// until an unwatch, a second watch of it on the connection, or the connection
    /// closing.
    async fn watch(self: Arc<Self>, conn: Conn, params: Value) -> Result<Value, RpcError> {
        let p: ChatGetParams = decode_required(params)?;
        // Subscribed before reading, so no message falls between the two.
        let rx = self.chat.live.subscribe();
        let chat = self.get(&p).await?;
        let seen = chat.messages.last().map_or(0, |m| m.id);
        let key: WatchKey = (conn.id(), p.id);
        let (generation, stop) = {
            let mut w = self.watches();
            w.next += 1;
            let generation = w.next;
            let stop = CancellationToken::new();
            if let Some((_, old)) = w.live.insert(key, (generation, stop.clone())) {
                old.cancel(); // a second watch of the same conversation replaces the first
            }
            (generation, stop)
        };
        let hub = Arc::clone(&self);
        drop(tokio::spawn(async move {
            hub.forward(conn, key, generation, seen, rx, stop).await;
        }));
        encode(&chat)
    }

    async fn forward(
        &self,
        conn: Conn,
        key: WatchKey,
        generation: u64,
        seen: i64,
        mut rx: broadcast::Receiver<MessageWire>,
        stop: CancellationToken,
    ) {
        let closed = conn.closed();
        loop {
            let msg = tokio::select! {
                () = stop.cancelled() => break,
                () = closed.cancelled() => break,
                msg = rx.recv() => msg,
            };
            let msg = match msg {
                Ok(msg) => msg,
                // The viewer watches again and reads the store; told, so it knows to.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    ended(
                        &conn,
                        key.1,
                        "the viewer fell behind; watch again to catch up",
                    )
                    .await;
                    break;
                }
                // The chat is gone: the daemon is stopping.
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if msg.conversation != key.1 || msg.id <= seen {
                continue;
            }
            let Ok(params) = serde_json::to_value(&msg) else {
                break;
            };
            if conn.notify(NOTIFY_CHAT_MESSAGE, params).await.is_err() {
                break; // the client is gone
            }
        }
        let mut w = self.watches();
        if w.live.get(&key).is_some_and(|(g, _)| *g == generation) {
            drop(w.live.remove(&key));
        }
    }

    fn unwatch(&self, conn: &Conn, params: Value) -> Result<Value, RpcError> {
        let p: ChatGetParams = decode_required(params)?;
        if let Some((_, stop)) = self.watches().live.remove(&(conn.id(), p.id)) {
            stop.cancel();
        }
        Ok(Value::Object(serde_json::Map::new()))
    }
}

/// Tells the client the daemon ended its watch of `conversation`.
async fn ended(conn: &Conn, conversation: i64, reason: &str) {
    let ended = ChatWatchEnded {
        id: conversation,
        reason: reason.to_owned(),
    };
    if let Ok(params) = serde_json::to_value(&ended) {
        // Best effort: the client may be gone already.
        let _sent = conn.notify(NOTIFY_CHAT_WATCH_ENDED, params).await;
    }
}

fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

fn conversation_wire(c: &ConversationRow) -> ConversationWire {
    ConversationWire {
        id: c.id,
        folder: c.folder.display().to_string(),
        title: c.title.clone(),
        created_at: rfc3339(c.created_at),
        updated_at: rfc3339(c.updated_at),
    }
}

fn message_wire(m: &MessageRow) -> MessageWire {
    MessageWire {
        id: m.id,
        conversation: m.conversation,
        role: m.role.to_string(),
        text: m.text.clone(),
        tasks: m.tasks.clone(),
        at: rfc3339(m.at),
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use openchef_api::{MessageWire, NOTIFY_CHAT_WATCH_ENDED};
    use openchef_runtime::BoxFuture;
    use openchef_runtime::linerpc::{LineSink, Options, Peer};
    use serde_json::Value;
    use tokio::sync::{broadcast, mpsc};
    use tokio_util::sync::CancellationToken;

    use super::{Chat, Hub};
    use crate::Conn;

    /// Captures the lines the daemon sends to the client.
    struct Capture(mpsc::UnboundedSender<Value>);

    impl LineSink for Capture {
        fn send_line(&self, line: Vec<u8>) -> BoxFuture<'static, io::Result<()>> {
            let v: Value = serde_json::from_slice(&line).unwrap();
            drop(self.0.send(v));
            Box::pin(async { Ok(()) })
        }
    }

    fn message(conversation: i64, id: i64) -> MessageWire {
        MessageWire {
            id,
            conversation,
            role: "chef".into(),
            text: format!("line {id}"),
            tasks: Vec::new(),
            at: String::new(),
        }
    }

    #[tokio::test]
    async fn a_viewer_that_falls_behind_is_told_its_watch_ended() {
        let dir = tempfile::tempdir().unwrap();
        let (service, _fake) = crate::chef::tests::service(dir.path()).await;
        let hub = Hub {
            service: service.clone(),
            chat: Chat::new(service),
            on_said: Arc::new(|_| Box::pin(async {})),
            watches: Mutex::default(),
        };
        let (sent_tx, mut sent) = mpsc::unbounded_channel();
        // The client never writes, and never closes while the test runs.
        let (reader, _writer) = io::pipe().unwrap();
        let (peer, _notes) = Peer::new(reader, Arc::new(Capture(sent_tx)), Options::default());
        let conn = Conn::for_test(1, peer);
        // One message more than the viewer's buffer holds: it has fallen behind.
        let (live, rx) = broadcast::channel(1);
        for id in 1..=2 {
            live.send(message(7, id)).unwrap();
        }
        hub.forward(conn, (1, 7), 1, 0, rx, CancellationToken::new())
            .await;
        let told = sent.try_recv().expect("the watch ended silently");
        assert_eq!(told["method"], NOTIFY_CHAT_WATCH_ENDED);
        assert_eq!(told["params"]["id"], 7);
    }
}
