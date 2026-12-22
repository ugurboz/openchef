//! The office's conversation methods (R7.O1, D-059): the user talks to Chef, one or
//! more conversations per project folder.

use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// Says something to Chef: [`ChatSendParams`], with the user's [`ChatChoices`] on the
/// same object → [`ChatSent`].
pub const METHOD_CHAT_SEND: &str = "chat/send";
/// A folder's conversations: [`ChatListParams`] → [`ConversationsWire`].
pub const METHOD_CHAT_LIST: &str = "chat/list";
/// One conversation and its latest messages: [`ChatGetParams`] → [`ChatWire`].
pub const METHOD_CHAT_GET: &str = "chat/get";
/// [`METHOD_CHAT_GET`]'s answer, then every new message of the conversation as
/// [`NOTIFY_CHAT_MESSAGE`] until [`METHOD_CHAT_UNWATCH`], the connection closing or
/// [`NOTIFY_CHAT_WATCH_ENDED`].
pub const METHOD_CHAT_WATCH: &str = "chat/watch";
/// Ends a conversation's watch: [`ChatGetParams`] (only `id`).
pub const METHOD_CHAT_UNWATCH: &str = "chat/unwatch";
/// Carries a [`MessageWire`]: the user said something (`role` `user`) or Chef did
/// (`chef`).
pub const NOTIFY_CHAT_MESSAGE: &str = "chat/message";
/// Carries [`ChatWatchEnded`] when the daemon ends a conversation's watch: the viewer
/// fell behind and watches again to catch up.
pub const NOTIFY_CHAT_WATCH_ENDED: &str = "chat/watch_ended";

/// How many messages `chat/get` and `chat/watch` return when the caller sets no limit.
pub const DEFAULT_MESSAGES: u32 = 200;

/// `chat/send`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSendParams {
    /// The caller's working directory, absolute; its project is the conversation's.
    pub dir: String,
    /// The conversation to continue; `None` opens a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<i64>,
    /// What the user says.
    pub text: String,
}

/// The user's current choices, sent on the same `chat/send` object as
/// [`ChatSendParams`] (#147, D-070): Chef uses them for the work it starts in that
/// conversation, as `/run` would. None set leaves the choice to Chef.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatChoices {
    /// The agent pinned for that work; none lets Chef or the router choose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The workspace mode of pipelines Chef starts (`isolated`, `team`; §8.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The importance floor (`low`, `normal`, `high`, `critical`; §7.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub importance: Option<String>,
    /// Overrides the repository's default permission mode.
    #[serde(
        rename = "permissionMode",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub permission_mode: Option<String>,
}

/// `chat/send`'s result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSent {
    /// The conversation, new or continued.
    pub conversation: ConversationWire,
    /// The user's message as recorded.
    pub message: MessageWire,
}

/// `chat/list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatListParams {
    /// The caller's working directory, absolute.
    pub dir: String,
    /// At most this many; `None` is 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// `chat/list`'s result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationsWire {
    /// The conversations, the one spoken in last first.
    pub conversations: Vec<ConversationWire>,
}

/// `chat/get`, `chat/watch` and `chat/unwatch`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatGetParams {
    /// The conversation.
    pub id: i64,
    /// At most this many of the latest messages; `None` is [`DEFAULT_MESSAGES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// A conversation and its latest messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatWire {
    /// The conversation.
    pub conversation: ConversationWire,
    /// Its latest messages, oldest first.
    pub messages: Vec<MessageWire>,
}

/// One conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationWire {
    /// Its id.
    pub id: i64,
    /// The project folder.
    pub folder: String,
    /// The start of its first message.
    pub title: String,
    /// The project's short name: its folder's name (a repository's top folder) (#422).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// The name Chef gave it (#422); absent until then, when `title` stands in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// When it was opened (RFC 3339).
    pub created_at: String,
    /// When its last message was said (RFC 3339).
    pub updated_at: String,
    /// The user's latest choices there, which `--continue` and `/resume` bring back.
    #[serde(default)]
    pub choices: ChatChoices,
}

/// One message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageWire {
    /// Its id, increasing in the order messages were said.
    pub id: i64,
    /// Its conversation.
    pub conversation: i64,
    /// `user` or `chef`.
    pub role: String,
    /// What was said.
    pub text: String,
    /// The tasks it is about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<String>,
    /// The short answers Chef offers to its question, shown as buttons (#575).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<String>,
    /// When (RFC 3339).
    pub at: String,
    /// The conversation's new name, on the Chef message that named or renamed it
    /// (#422), so a watcher updates its header at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Where Chef moved the work, on the Chef message that says so (D-089): a watcher
    /// follows it to that project and conversation. Live only, never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<MovedWire>,
    /// OpenChef's own line while Chef still works on its answer (another agent took over
    /// as Chef): whoever waits for the answer goes on waiting. Live only, never stored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
}

/// The project and conversation Chef moved the work to (D-089).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedWire {
    /// The conversation the work continues in.
    pub conversation: i64,
    /// Its project folder.
    pub folder: String,
}

/// Tells a client the daemon ended its watch of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatWatchEnded {
    /// The conversation.
    pub id: i64,
    /// Why.
    pub reason: String,
}

impl Client {
    /// Says `params.text` to Chef.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn chat_send(&self, params: &ChatSendParams) -> Result<ChatSent, Error> {
        self.call(METHOD_CHAT_SEND, params).await
    }

    /// Says `params.text` to Chef with the user's current `choices` for the work Chef
    /// starts in the conversation (#147).
    ///
    /// # Errors
    ///
    /// When the call fails, or a choice is not in its vocabulary.
    pub async fn chat_send_choosing(
        &self,
        params: &ChatSendParams,
        choices: &ChatChoices,
    ) -> Result<ChatSent, Error> {
        /// One object on the wire: the message and the choices side by side.
        #[derive(Serialize)]
        struct Both<'a> {
            #[serde(flatten)]
            params: &'a ChatSendParams,
            #[serde(flatten)]
            choices: &'a ChatChoices,
        }
        self.call(METHOD_CHAT_SEND, Both { params, choices }).await
    }

    /// A folder's conversations.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn chat_list(&self, params: &ChatListParams) -> Result<ConversationsWire, Error> {
        self.call(METHOD_CHAT_LIST, params).await
    }

    /// A conversation and its latest messages.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn chat_get(&self, params: &ChatGetParams) -> Result<ChatWire, Error> {
        self.call(METHOD_CHAT_GET, params).await
    }

    /// Like [`Self::chat_get`], then new messages arrive as notifications.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn chat_watch(&self, params: &ChatGetParams) -> Result<ChatWire, Error> {
        self.call(METHOD_CHAT_WATCH, params).await
    }

    /// Ends a conversation's watch.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn chat_unwatch(&self, id: i64) -> Result<(), Error> {
        let _ack: serde_json::Value = self
            .call(METHOD_CHAT_UNWATCH, &ChatGetParams { id, limit: None })
            .await?;
        Ok(())
    }
}
