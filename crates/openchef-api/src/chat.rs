//! The office's conversation methods (R7.O1, D-059): the user talks to Chef, one or
//! more conversations per project folder.

use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// Says something to Chef: [`ChatSendParams`] → [`ChatSent`].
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
    /// When it was opened (RFC 3339).
    pub created_at: String,
    /// When its last message was said (RFC 3339).
    pub updated_at: String,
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
    /// When (RFC 3339).
    pub at: String,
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
