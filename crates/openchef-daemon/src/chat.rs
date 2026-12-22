//! The office's conversation API (R7.O1, D-059): `chat/send`, `chat/list`, `chat/get`
//! and watches that forward a conversation's new messages to the connection. What the
//! user says is recorded first, then handed to Chef as its top-priority trigger.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use openchef_api::{
    ChatChoices, ChatGetParams, ChatListParams, ChatSendParams, ChatSent, ChatWatchEnded, ChatWire,
    ConversationWire, ConversationsWire, DEFAULT_MESSAGES, METHOD_CHAT_GET, METHOD_CHAT_LIST,
    METHOD_CHAT_SEND, METHOD_CHAT_UNWATCH, METHOD_CHAT_WATCH, MessageWire, MovedWire,
    NOTIFY_CHAT_MESSAGE, NOTIFY_CHAT_WATCH_ENDED,
};
use openchef_core::{Importance, Mode, PermissionMode};
use openchef_engine::service::Service;
use openchef_runtime::BoxFuture;
use openchef_runtime::linerpc::RpcError;
use openchef_store::{ConversationRow, MessageRow, Role};
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::tasks::{decode, decode_required, encode, parse_opt, rpc_err};
use crate::{Conn, Method};

/// How many new messages a slow viewer may miss before its watch ends (it is told,
/// [`NOTIFY_CHAT_WATCH_ENDED`]); it can watch again, the store has everything.
const LIVE_BUFFER: usize = 256;
/// How far back `moved` looks for the user's last message.
const MOVE_LOOKBACK: u32 = 20;
/// `chat/list`'s default.
const DEFAULT_CONVERSATIONS: u32 = 50;

/// A message the user said to Chef (R7.O1): Chef's top-priority trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    /// The message's id: what Chef names as the user's consent.
    pub id: i64,
    /// The conversation.
    pub conversation: i64,
    /// Its project folder.
    pub folder: String,
    /// What the user said.
    pub text: String,
    /// The user's choices it came with.
    pub choices: Choices,
    /// The conversation's name (#422); `None` until Chef names it.
    pub name: Option<String>,
}

/// How far back a starting daemon looks for messages the last one left unanswered: a
/// computer shut down for the night still owes an answer, an older request is stale.
const UNANSWERED: time::Duration = time::Duration::days(1);

/// What the user said that no daemon has answered, oldest first (D-122).
pub(crate) async fn unanswered(
    service: &openchef_engine::service::Service,
) -> Result<Vec<Said>, openchef_engine::service::Error> {
    let since = time::OffsetDateTime::now_utc() - UNANSWERED;
    let left = service.unanswered(since).await?;
    Ok(left
        .into_iter()
        .map(|(conv, msg)| Said {
            id: msg.id,
            conversation: conv.id,
            folder: conv.folder.display().to_string(),
            text: msg.text,
            choices: serde_json::from_str(&conv.choices)
                .ok()
                .and_then(|c| Choices::from_wire(c).ok())
                .unwrap_or_default(),
            name: conv.name,
        })
        .collect())
}

/// The user's choices for the work Chef starts in a conversation (#147, D-070), as
/// `/run` takes them; none set leaves each to Chef.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choices {
    /// The agent pinned.
    pub agent: Option<String>,
    /// The workspace mode of the pipelines Chef starts.
    pub mode: Option<Mode>,
    /// The importance floor.
    pub importance: Option<Importance>,
    /// The permission mode, over the repository's default.
    pub permissions: Option<PermissionMode>,
}

impl Choices {
    /// The choices from the wire, each checked against its vocabulary.
    fn from_wire(c: ChatChoices) -> Result<Self, RpcError> {
        Ok(Self {
            agent: c.agent.filter(|a| !a.is_empty()),
            mode: parse_opt(c.mode.as_deref())?,
            importance: parse_opt(c.importance.as_deref())?,
            permissions: parse_opt(c.permission_mode.as_deref())?,
        })
    }

    /// The choices set, as `agent opus, mode team`; empty when none is.
    #[must_use]
    pub fn summary(&self) -> String {
        [
            ("agent", self.agent.as_deref()),
            ("mode", self.mode.map(Mode::as_str)),
            ("importance", self.importance.map(Importance::as_str)),
            ("permissions", self.permissions.map(PermissionMode::as_str)),
        ]
        .iter()
        .filter_map(|(k, v)| v.map(|v| format!("{k} {v}")))
        .collect::<Vec<_>>()
        .join(", ")
    }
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
    /// The user's latest choices per conversation, for Chef's `start_task` (D-070). A
    /// small leaf value, never held across `.await` (D-030).
    choices: Arc<Mutex<HashMap<i64, Choices>>>,
}

impl Chat {
    /// The conversations of `service`, with no watcher yet.
    #[must_use]
    pub fn new(service: Service) -> Self {
        let (live, _) = broadcast::channel(LIVE_BUFFER);
        Self {
            service,
            live,
            choices: Arc::default(),
        }
    }

    /// The user's latest choices in `conversation` (D-070).
    #[must_use]
    pub fn choices(&self, conversation: i64) -> Choices {
        self.chosen()
            .get(&conversation)
            .cloned()
            .unwrap_or_default()
    }

    /// Keeps `choices` as the user's latest in `conversation`; none set forgets them.
    fn chose(&self, conversation: i64, choices: Choices) {
        let mut chosen = self.chosen();
        if choices == Choices::default() {
            drop(chosen.remove(&conversation));
        } else {
            drop(chosen.insert(conversation, choices));
        }
    }

    /// Takes the stored `choices` of `conversation` unless the user chose since.
    fn remember(&self, conversation: i64, choices: &ChatChoices) {
        let Ok(choices) = Choices::from_wire(choices.clone()) else {
            return; // a stored value from an older vocabulary: the next message sets it
        };
        if choices != Choices::default() {
            let _ = self.chosen().entry(conversation).or_insert(choices);
        }
    }

    fn chosen(&self) -> MutexGuard<'_, HashMap<i64, Choices>> {
        self.choices.lock().unwrap_or_else(PoisonError::into_inner)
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
        answers: Vec<String>,
        name: Option<&str>,
    ) -> Result<MessageWire, openchef_engine::service::Error> {
        // Named before the message, so a refused name records nothing.
        let name = match name {
            Some(n) => Some(self.service.name_conversation(conversation, n).await?),
            None => None,
        };
        let msg = self
            .service
            .chef_asked(conversation, text, tasks, answers)
            .await?;
        let message = MessageWire {
            name,
            ..message_wire(&msg)
        };
        self.publish(&message);
        Ok(message)
    }

    /// Says OpenChef's own line in `conversation`, which answers nothing (D-122); `more`
    /// when Chef's answer still follows ([`MessageWire::more`]).
    ///
    /// # Errors
    ///
    /// An unknown conversation, store failures.
    pub async fn line(
        &self,
        conversation: i64,
        text: &str,
        more: bool,
    ) -> Result<(), openchef_engine::service::Error> {
        let msg = self
            .service
            .chef_line(conversation, text, Vec::new())
            .await?;
        self.publish(&MessageWire {
            more,
            ..message_wire(&msg)
        });
        Ok(())
    }

    /// Moves the work of conversation `from` to the project of `dir` (D-089): it
    /// continues in a new conversation there (D-113); Chef is told what the project's
    /// earlier conversations did, and asks before it goes on with any of it. The user's last
    /// message in `from` comes along; a Chef line in `from` says where the work went and
    /// carries [`MovedWire`] so its watchers follow. Returns the conversation and its
    /// project; `from` itself when it is already that project's.
    ///
    /// # Errors
    ///
    /// An unknown conversation or folder, a conversation the user said nothing in, store
    /// failures.
    pub async fn moved(
        &self,
        from: i64,
        dir: &Path,
    ) -> Result<(i64, PathBuf), openchef_engine::service::Error> {
        use openchef_engine::service::Error;
        let (old, messages) = self.service.conversation(from, MOVE_LOOKBACK).await?;
        let project = self.service.project_of(dir).await?;
        if old.folder == project {
            return Ok((from, project));
        }
        let last = messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .ok_or_else(|| Error::Invalid(format!("conversation {from} has no message to move")))?;
        let (to, carried) = self.service.user_said(&project, None, &last.text).await?;
        self.publish(&message_wire(&carried));
        let choices = self.choices(from);
        if self.choices(to.id) == Choices::default() {
            self.chose(to.id, choices);
        }
        let folder = project.to_string_lossy().into_owned();
        let text = format!("Moved to {folder}: the work continues there.");
        let note = self.service.chef_said(from, &text, Vec::new()).await?;
        self.publish(&MessageWire {
            moved_to: Some(MovedWire {
                conversation: to.id,
                folder,
            }),
            ..message_wire(&note)
        });
        Ok((to.id, project))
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
    /// to Chef with the user's choices, which Chef's next tasks there use (D-070).
    async fn send(&self, params: Value) -> Result<Value, RpcError> {
        let p: ChatSendParams = decode_required(params.clone())?;
        // Checked before anything is recorded: a bad choice leaves no message behind.
        let wire: ChatChoices = decode(params)?;
        let choices = Choices::from_wire(wire.clone())?;
        let (mut conv, msg) = self
            .service
            .user_said(Path::new(&p.dir), p.conversation, &p.text)
            .await
            .map_err(|e| rpc_err(&e))?;
        // A struct of optional strings always serializes.
        conv.choices = serde_json::to_string(&wire).unwrap_or_else(|_| "{}".to_owned());
        self.service
            .conversation_chose(conv.id, &conv.choices)
            .await
            .map_err(|e| rpc_err(&e))?;
        let message = message_wire(&msg);
        self.chat.publish(&message);
        self.chat.chose(conv.id, choices.clone());
        (self.on_said)(Said {
            id: msg.id,
            conversation: conv.id,
            folder: conv.folder.display().to_string(),
            text: msg.text.clone(),
            choices,
            name: conv.name.clone(),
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
        let conversation = conversation_wire(&conv);
        // After a daemon restart Chef's copy is empty: the stored choices fill it.
        self.chat.remember(conv.id, &conversation.choices);
        Ok(ChatWire {
            conversation,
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
        // The project's own name: a repository's top folder, or the folder (#422).
        project: c
            .folder
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        name: c.name.clone(),
        created_at: rfc3339(c.created_at),
        updated_at: rfc3339(c.updated_at),
        // A broken stored value only loses the choices, which the next message sets.
        choices: serde_json::from_str(&c.choices).unwrap_or_default(),
    }
}

fn message_wire(m: &MessageRow) -> MessageWire {
    MessageWire {
        id: m.id,
        conversation: m.conversation,
        role: m.role.to_string(),
        text: m.text.clone(),
        tasks: m.tasks.clone(),
        answers: m.answers.clone(),
        at: rfc3339(m.at),
        name: None,
        moved_to: None,
        more: false,
    }
}

#[cfg(test)]
pub(crate) mod tests {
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

    /// #422: the wire names the project by its folder and carries Chef's name.
    #[test]
    fn a_conversation_names_its_project() {
        let at = time::OffsetDateTime::UNIX_EPOCH;
        let row = openchef_store::ConversationRow {
            id: 1,
            folder: std::path::PathBuf::from("/work/ocw-repo"),
            title: "add a discount code".into(),
            created_at: at,
            updated_at: at,
            choices: "{}".into(),
            name: Some("Cart discount codes".into()),
        };
        let w = super::conversation_wire(&row);
        assert_eq!(w.project, "ocw-repo");
        assert_eq!(w.name.as_deref(), Some("Cart discount codes"));
        assert_eq!(w.title, "add a discount code");
    }

    /// Captures the lines the daemon sends to the client.
    struct Capture(mpsc::UnboundedSender<Value>);

    impl LineSink for Capture {
        fn send_line(&self, line: Vec<u8>) -> BoxFuture<'static, io::Result<()>> {
            let v: Value = serde_json::from_slice(&line).unwrap();
            drop(self.0.send(v));
            Box::pin(async { Ok(()) })
        }
    }

    /// `chat/send` with `params` on `chat`, as a client calls it; what the user said
    /// goes to `on_said`.
    pub(crate) async fn send(
        chat: &Chat,
        on_said: super::OnSaid,
        params: Value,
    ) -> Result<Value, openchef_runtime::linerpc::RpcError> {
        let hub = Hub {
            service: chat.service.clone(),
            chat: chat.clone(),
            on_said,
            watches: Mutex::default(),
        };
        hub.send(params).await
    }

    fn message(conversation: i64, id: i64) -> MessageWire {
        MessageWire {
            id,
            conversation,
            role: "chef".into(),
            text: format!("line {id}"),
            tasks: Vec::new(),
            answers: Vec::new(),
            at: String::new(),
            name: None,
            moved_to: None,
            more: false,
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
