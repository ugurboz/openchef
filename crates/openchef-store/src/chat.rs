//! The office's conversations (R7.O1, D-059): what the user and Chef said, per project
//! folder.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use rusqlite::{OptionalExtension as _, Row, params};
use time::OffsetDateTime;

use crate::sql::{folder_key, format_time, parse_time};
use crate::{Error, Store};

/// Who said a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The user.
    User,
    /// Chef.
    Chef,
}

impl Role {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Chef => "chef",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Role {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "user" => Ok(Self::User),
            "chef" => Ok(Self::Chef),
            other => Err(Error::Invalid(format!("unknown role {other:?}"))),
        }
    }
}

/// One conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationRow {
    /// Its id.
    pub id: i64,
    /// The project folder it belongs to.
    pub folder: PathBuf,
    /// A short title: the start of the first message.
    pub title: String,
    /// When it was opened.
    pub created_at: OffsetDateTime,
    /// When its last message was said.
    pub updated_at: OffsetDateTime,
    /// The user's latest choices there, as JSON (`{}` for none); the daemon owns the
    /// shape.
    pub choices: String,
    /// The name Chef gave it (#422); `None` until then.
    pub name: Option<String>,
}

/// One message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRow {
    /// Its id, increasing in the order messages were said.
    pub id: i64,
    /// Its conversation.
    pub conversation: i64,
    /// Who said it.
    pub role: Role,
    /// What was said.
    pub text: String,
    /// The tasks it is about (a plan, a result).
    pub tasks: Vec<String>,
    /// The short answers Chef offers to a question it asks (#575); empty otherwise.
    pub answers: Vec<String>,
    /// When.
    pub at: OffsetDateTime,
}

const CONVERSATION_COLUMNS: &str = "id, folder, title, created_at, updated_at, choices, name";
const MESSAGE_COLUMNS: &str = "id, conversation_id, role, text, tasks, at, answers";

type RawConversation = (i64, String, String, String, String, String, Option<String>);

fn conversation_row(r: &Row<'_>) -> rusqlite::Result<RawConversation> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
    ))
}

fn conversation_of(raw: RawConversation) -> Result<ConversationRow, Error> {
    let (id, folder, title, created, updated, choices, name) = raw;
    Ok(ConversationRow {
        id,
        folder: folder.into(),
        title,
        created_at: parse_time("conversations.created_at", &created)?,
        updated_at: parse_time("conversations.updated_at", &updated)?,
        choices,
        name,
    })
}

type RawMessage = (i64, i64, String, String, String, String, String);

fn message_row(r: &Row<'_>) -> rusqlite::Result<RawMessage> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
    ))
}

fn message_of(raw: RawMessage) -> Result<MessageRow, Error> {
    let (id, conversation, role, text, tasks, at, answers) = raw;
    let tasks = serde_json::from_str(&tasks).map_err(|_| Error::Corrupt {
        column: "messages.tasks",
        value: tasks.clone(),
    })?;
    let answers = serde_json::from_str(&answers).map_err(|_| Error::Corrupt {
        column: "messages.answers",
        value: answers.clone(),
    })?;
    Ok(MessageRow {
        id,
        conversation,
        role: role.parse()?,
        text,
        tasks,
        answers,
        at: parse_time("messages.at", &at)?,
    })
}

fn path_text(p: &Path) -> Result<String, Error> {
    p.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Invalid(format!("folder {} is not valid UTF-8", p.display())))
}

impl Store {
    /// Opens a conversation in `folder`.
    ///
    /// # Errors
    ///
    /// Store failures, a folder that is not UTF-8.
    pub async fn create_conversation(
        &self,
        folder: &Path,
        title: &str,
    ) -> Result<ConversationRow, Error> {
        let folder_text = path_text(folder)?;
        let (folder, title, now) = (folder.to_path_buf(), title.to_owned(), self.now());
        self.write(move |tx| {
            let _ = tx.execute(
                "INSERT INTO conversations (folder, title, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?3)",
                params![folder_text, title, format_time(now)],
            )?;
            Ok(ConversationRow {
                id: tx.last_insert_rowid(),
                folder,
                title,
                created_at: now,
                updated_at: now,
                choices: "{}".to_owned(),
                name: None,
            })
        })
        .await
    }

    /// The conversation `id`.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for an unknown id, store failures.
    pub async fn conversation(&self, id: i64) -> Result<ConversationRow, Error> {
        self.read(move |c| {
            let raw = c
                .query_row(
                    &format!("SELECT {CONVERSATION_COLUMNS} FROM conversations WHERE id = ?1"),
                    [id],
                    conversation_row,
                )
                .optional()?
                .ok_or_else(|| Error::NotFound(format!("conversation {id}")))?;
            conversation_of(raw)
        })
        .await
    }

    /// `folder`'s conversations, the one spoken in last first (by message order, not
    /// time: two messages may share a clock tick).
    ///
    /// # Errors
    ///
    /// Store failures, a folder that is not UTF-8.
    pub async fn conversations(
        &self,
        folder: &Path,
        limit: u32,
    ) -> Result<Vec<ConversationRow>, Error> {
        let folder = path_text(folder)?;
        self.read(move |c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {CONVERSATION_COLUMNS} FROM conversations c WHERE {} = {} \
                 ORDER BY (SELECT MAX(m.id) FROM messages m WHERE m.conversation_id = c.id) DESC, \
                 id DESC LIMIT ?2",
                folder_key("folder"),
                folder_key("?1")
            ))?;
            let rows = stmt.query_map(params![folder, limit], conversation_row)?;
            rows.map(|r| conversation_of(r?)).collect()
        })
        .await
    }

    /// Keeps `choices` (JSON) as the user's latest in `conversation`.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for an unknown conversation, store failures.
    pub async fn set_conversation_choices(
        &self,
        conversation: i64,
        choices: &str,
    ) -> Result<(), Error> {
        let choices = choices.to_owned();
        self.write(move |tx| {
            let changed = tx.execute(
                "UPDATE conversations SET choices = ?2 WHERE id = ?1",
                params![conversation, choices],
            )?;
            if changed == 0 {
                return Err(Error::NotFound(format!("conversation {conversation}")));
            }
            Ok(())
        })
        .await
    }

    /// Names `conversation` (#422), replacing an earlier name.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for an unknown conversation, store failures.
    pub async fn set_conversation_name(&self, conversation: i64, name: &str) -> Result<(), Error> {
        let name = name.to_owned();
        self.write(move |tx| {
            let changed = tx.execute(
                "UPDATE conversations SET name = ?2 WHERE id = ?1",
                params![conversation, name],
            )?;
            if changed == 0 {
                return Err(Error::NotFound(format!("conversation {conversation}")));
            }
            Ok(())
        })
        .await
    }

    /// Records a message in `conversation` and marks the conversation spoken in.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for an unknown conversation, store failures.
    pub async fn add_message(
        &self,
        conversation: i64,
        role: Role,
        text: &str,
        tasks: Vec<String>,
    ) -> Result<MessageRow, Error> {
        self.add_message_with(conversation, role, text, tasks, Vec::new())
            .await
    }

    /// [`Store::add_message`] with the short answers Chef offers to its question.
    ///
    /// # Errors
    ///
    /// As [`Store::add_message`].
    pub async fn add_message_with(
        &self,
        conversation: i64,
        role: Role,
        text: &str,
        tasks: Vec<String>,
        answers: Vec<String>,
    ) -> Result<MessageRow, Error> {
        let tasks_json = serde_json::to_string(&tasks)
            .map_err(|e| Error::Invalid(format!("message tasks: {e}")))?;
        let answers_json = serde_json::to_string(&answers)
            .map_err(|e| Error::Invalid(format!("message answers: {e}")))?;
        let (text, now) = (text.to_owned(), self.now());
        self.write(move |tx| {
            let changed = tx.execute(
                "UPDATE conversations SET updated_at = ?2 WHERE id = ?1",
                params![conversation, format_time(now)],
            )?;
            if changed == 0 {
                return Err(Error::NotFound(format!("conversation {conversation}")));
            }
            let _ = tx.execute(
                "INSERT INTO messages (conversation_id, role, text, tasks, at, answers) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    conversation,
                    role.as_str(),
                    text,
                    tasks_json,
                    format_time(now),
                    answers_json
                ],
            )?;
            Ok(MessageRow {
                id: tx.last_insert_rowid(),
                conversation,
                role,
                text,
                tasks,
                answers,
                at: now,
            })
        })
        .await
    }

    /// The last `limit` messages of `conversation`, oldest first.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn messages(&self, conversation: i64, limit: u32) -> Result<Vec<MessageRow>, Error> {
        self.read(move |c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {MESSAGE_COLUMNS} FROM (SELECT {MESSAGE_COLUMNS} FROM messages \
                 WHERE conversation_id = ?1 ORDER BY id DESC LIMIT ?2) ORDER BY id"
            ))?;
            let rows = stmt.query_map(params![conversation, limit], message_row)?;
            rows.map(|r| message_of(r?)).collect()
        })
        .await
    }

    /// Message `id`.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for an unknown id, store failures.
    pub async fn message(&self, id: i64) -> Result<MessageRow, Error> {
        self.read(move |c| {
            let raw = c
                .query_row(
                    &format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE id = ?1"),
                    [id],
                    message_row,
                )
                .optional()?
                .ok_or_else(|| Error::NotFound(format!("message {id}")))?;
            message_of(raw)
        })
        .await
    }

    /// Chef's latest message about `task`: where it presented the task's plan or
    /// result (R7.O2, D-061).
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn presented(&self, task: &str) -> Result<Option<MessageRow>, Error> {
        let task = task.to_owned();
        self.read(move |c| {
            let raw = c
                .query_row(
                    &format!(
                        "SELECT {MESSAGE_COLUMNS} FROM messages WHERE role = 'chef' AND \
                         EXISTS (SELECT 1 FROM json_each(messages.tasks) WHERE value = ?1) \
                         ORDER BY id DESC LIMIT 1"
                    ),
                    [task],
                    message_row,
                )
                .optional()?;
            raw.map(message_of).transpose()
        })
        .await
    }

    /// Marks `message` as OpenChef's own line in Chef's name, not Chef's answer.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn mark_line(&self, message: i64) -> Result<(), Error> {
        self.write(move |tx| {
            let _ = tx.execute("UPDATE messages SET line = 1 WHERE id = ?1", [message])?;
            Ok(())
        })
        .await
    }

    /// The user's messages since `since` with nothing of Chef's after them in their
    /// conversation, oldest first: a daemon that stopped had not answered them.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn unanswered(
        &self,
        since: OffsetDateTime,
    ) -> Result<Vec<(ConversationRow, MessageRow)>, Error> {
        let rows: Vec<MessageRow> = self
            .read(|c| {
                let mut q = c.prepare(&format!(
                    "SELECT {MESSAGE_COLUMNS} FROM messages u WHERE role = 'user' AND NOT EXISTS (\
                     SELECT 1 FROM messages a WHERE a.role = 'chef' AND a.line = 0 AND a.id > u.id AND \
                     a.conversation_id = u.conversation_id) ORDER BY id"
                ))?;
                let raw = q
                    .query_map([], message_row)?
                    .collect::<Result<Vec<_>, _>>()?;
                raw.into_iter().map(message_of).collect()
            })
            .await?;
        let mut out = Vec::new();
        for m in rows.into_iter().filter(|m| m.at >= since) {
            out.push((self.conversation(m.conversation).await?, m));
        }
        Ok(out)
    }

    /// Chef's latest question about `task` (a message with answers to pick from, or with a
    /// `?` that ends a word: two questions in one message have no answers), when the user
    /// wrote nothing in its conversation since (#629).
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn open_question(&self, task: &str) -> Result<Option<MessageRow>, Error> {
        let task = task.to_owned();
        self.read(move |c| {
            let raw = c
                .query_row(
                    &format!(
                        "SELECT {MESSAGE_COLUMNS} FROM messages q WHERE id = (\
                         SELECT MAX(id) FROM messages WHERE role = 'chef' AND (answers <> '[]' OR \
                         text GLOB '*[?？]' OR text GLOB '*[?？][^A-Za-z0-9=&`]*') AND \
                         EXISTS (SELECT 1 FROM json_each(messages.tasks) WHERE value = ?1)) \
                         AND NOT EXISTS (SELECT 1 FROM messages u WHERE u.role = 'user' AND \
                         u.conversation_id = q.conversation_id AND u.id > q.id)"
                    ),
                    [task],
                    message_row,
                )
                .optional()?;
            raw.map(message_of).transpose()
        })
        .await
    }
}
