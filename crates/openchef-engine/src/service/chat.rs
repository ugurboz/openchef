//! The office's conversations (R7.O1, D-059): the store side, keyed by the project
//! folder the way tasks are.

use std::path::{Path, PathBuf};

use openchef_gitws::Repo;
use openchef_store::{ConversationRow, MessageRow, Role};

use super::{Error, Service, plain_path};

/// A conversation's title: the start of its first message, on one line.
const TITLE_CHARS: usize = 60;

impl Service {
    /// The project `dir` belongs to, spelled as tasks record it: a repository's root, or
    /// the folder itself outside any repository.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a folder that does not exist or a broken repository.
    pub async fn project_of(&self, dir: &Path) -> Result<PathBuf, Error> {
        match Repo::open(dir).await {
            Ok(repo) => Ok(repo.root),
            Err(openchef_gitws::Error::NotRepository { .. }) => std::fs::canonicalize(dir)
                .map(plain_path)
                .map_err(|e| Error::Invalid(format!("{}: {e}", dir.display()))),
            Err(e) => Err(Error::Invalid(e.to_string())),
        }
    }

    /// Records what the user said in `conversation`, or in a new conversation of
    /// `folder`'s project when `conversation` is `None`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an empty message or a conversation of another project,
    /// store failures.
    pub async fn user_said(
        &self,
        dir: &Path,
        conversation: Option<i64>,
        text: &str,
    ) -> Result<(ConversationRow, MessageRow), Error> {
        let text = text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("say something: the message is empty".into()));
        }
        let folder = self.project_of(dir).await?;
        let store = &self.inner.store;
        let conv = match conversation {
            Some(id) => {
                let c = store.conversation(id).await?;
                if c.folder != folder {
                    return Err(Error::Invalid(format!(
                        "conversation {id} belongs to {}, not {}",
                        c.folder.display(),
                        folder.display()
                    )));
                }
                c
            }
            None => store.create_conversation(&folder, &title(text)).await?,
        };
        let msg = store
            .add_message(conv.id, Role::User, text, Vec::new())
            .await?;
        Ok((conv, msg))
    }

    /// Records what Chef said in `conversation`, about `tasks`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an empty message, store failures.
    pub async fn chef_said(
        &self,
        conversation: i64,
        text: &str,
        tasks: Vec<String>,
    ) -> Result<MessageRow, Error> {
        let text = text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("Chef's message is empty".into()));
        }
        Ok(self
            .inner
            .store
            .add_message(conversation, Role::Chef, text, tasks)
            .await?)
    }

    /// The conversations of `dir`'s project, the one spoken in last first.
    ///
    /// # Errors
    ///
    /// Store failures, a folder that does not exist.
    pub async fn conversations(
        &self,
        dir: &Path,
        limit: u32,
    ) -> Result<Vec<ConversationRow>, Error> {
        let folder = self.project_of(dir).await?;
        Ok(self.inner.store.conversations(&folder, limit).await?)
    }

    /// Conversation `id` and its last `limit` messages, oldest first.
    ///
    /// # Errors
    ///
    /// Store failures, an unknown conversation.
    pub async fn conversation(
        &self,
        id: i64,
        limit: u32,
    ) -> Result<(ConversationRow, Vec<MessageRow>), Error> {
        let store = &self.inner.store;
        let conv = store.conversation(id).await?;
        let messages = store.messages(id, limit).await?;
        Ok((conv, messages))
    }
}

/// The first line of `text`, cut at [`TITLE_CHARS`] characters.
fn title(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    let mut out: String = line.chars().take(TITLE_CHARS).collect();
    if line.chars().count() > TITLE_CHARS {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::title;

    #[test]
    fn a_title_is_the_first_line_cut_short() {
        assert_eq!(title("fix the login\nand the logout"), "fix the login");
        let long = "a".repeat(70);
        assert_eq!(title(&long), format!("{}…", "a".repeat(60)));
    }
}
