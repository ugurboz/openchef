//! The office's conversations (R7.O1, D-059): the store side, keyed by the project
//! folder the way tasks are.

use std::path::{Path, PathBuf};

use openchef_core::{Mode, Task, TaskId, Workspace};
use openchef_gitws::FileChange;
use openchef_gitws::Repo;
use openchef_store::{ConversationRow, MessageRow, Role};

use super::{Error, Located, Service, plain_path};

/// A conversation's title: the start of its first message, on one line.
const TITLE_CHARS: usize = 60;

/// The longest name a conversation takes (#422): a few words, as a chat title.
pub const MAX_NAME: usize = 60;

/// How many answers Chef may offer under one question (#575).
pub const ANSWERS: usize = 4;
/// How long one offered answer may be, in characters.
pub const ANSWER_LEN: usize = 40;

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

    /// Makes the plain folder `dir` a git repository with a first commit of its files
    /// (D-103); returns its root. Refused while a task works in it or around it.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a repository, a busy, home or too big folder, git failures.
    pub async fn make_repository(&self, dir: &Path) -> Result<PathBuf, Error> {
        // Held until the repository exists: no task starts in the folder meanwhile.
        let claim = TaskId::generate().map_err(|e| Error::Invalid(e.to_string()))?;
        let (located, _admission) = self
            .inner
            .locate(&claim, dir, Mode::Isolated, false)
            .await?;
        match located {
            Located::Git(root) => Err(Error::Invalid(format!(
                "{} is a git repository already",
                root.display()
            ))),
            Located::Folder(folder) => {
                openchef_gitws::create_repository(&folder)
                    .await
                    .map_err(|e| Error::Invalid(e.to_string()))?;
                Ok(folder)
            }
        }
    }

    /// Commits `files` of `dir`'s repository on the open branch (D-127); returns the
    /// commit and the project's hooks that did not run on it.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] outside a repository or when git cannot commit them.
    pub async fn commit_files(
        &self,
        dir: &Path,
        files: &[String],
        message: &str,
    ) -> Result<(String, Vec<String>), Error> {
        let git = |e: openchef_gitws::Error| Error::Invalid(e.to_string());
        let repo = Repo::open(dir).await.map_err(git)?;
        let commit = repo.commit_files(files, message).await.map_err(git)?;
        Ok((commit, repo.commit_hooks().await))
    }

    /// Pushes `branch` of `dir`'s repository to its remote, or to the GitHub repository
    /// `new` made for it (D-104), whichever branch is checked out.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] outside a repository, for a branch that is gone, without a
    /// remote or a name, when `gh` or the push fails.
    pub async fn publish(
        &self,
        dir: &Path,
        branch: &str,
        new: Option<&openchef_gitws::NewRemote>,
    ) -> Result<openchef_gitws::Published, Error> {
        openchef_gitws::publish(dir, branch, new)
            .await
            .map_err(|e| Error::Invalid(e.to_string()))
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

    /// Keeps `choices` (JSON) as the user's latest in `conversation` (D-070).
    ///
    /// # Errors
    ///
    /// Store failures, an unknown conversation.
    pub async fn conversation_chose(&self, conversation: i64, choices: &str) -> Result<(), Error> {
        Ok(self
            .inner
            .store
            .set_conversation_choices(conversation, choices)
            .await?)
    }

    /// Names `conversation` as Chef chose (#422): one line of 1 to [`MAX_NAME`]
    /// characters, trimmed; returns the name kept.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an empty, multi-line or too long name; an unknown
    /// conversation; store failures.
    pub async fn name_conversation(&self, conversation: i64, name: &str) -> Result<String, Error> {
        let name = name.trim();
        if name.is_empty() || name.contains('\n') || name.chars().count() > MAX_NAME {
            return Err(Error::Invalid(format!(
                "a conversation's name is one line of 1 to {MAX_NAME} characters"
            )));
        }
        self.inner
            .store
            .set_conversation_name(conversation, name)
            .await?;
        Ok(name.to_owned())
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
        self.chef_wrote(conversation, text, tasks, Vec::new(), false)
            .await
    }

    /// [`Service::chef_said`] for OpenChef's own line (Chef waits for quota, a request
    /// waits): it answers no message of the user's (D-122).
    ///
    /// # Errors
    ///
    /// As [`Service::chef_said`].
    pub async fn chef_line(
        &self,
        conversation: i64,
        text: &str,
        tasks: Vec<String>,
    ) -> Result<MessageRow, Error> {
        self.chef_wrote(conversation, text, tasks, Vec::new(), true)
            .await
    }

    /// [`Service::chef_said`] with short answers the user can pick (#575): at most
    /// [`ANSWERS`], each one line of at most [`ANSWER_LEN`] characters.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an empty message or answers beyond those limits; store
    /// failures.
    pub async fn chef_asked(
        &self,
        conversation: i64,
        text: &str,
        tasks: Vec<String>,
        answers: Vec<String>,
    ) -> Result<MessageRow, Error> {
        let answers: Vec<String> = answers.iter().map(|a| a.trim().to_owned()).collect();
        if answers.len() > ANSWERS
            || answers
                .iter()
                .any(|a| a.is_empty() || a.contains('\n') || a.chars().count() > ANSWER_LEN)
        {
            return Err(Error::Invalid(format!(
                "answers: at most {ANSWERS}, each one line of 1-{ANSWER_LEN} characters"
            )));
        }
        self.chef_wrote(conversation, text, tasks, answers, false)
            .await
    }

    async fn chef_wrote(
        &self,
        conversation: i64,
        text: &str,
        tasks: Vec<String>,
        answers: Vec<String>,
        line: bool,
    ) -> Result<MessageRow, Error> {
        let text = text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("Chef's message is empty".into()));
        }
        let store = &self.inner.store;
        Ok(store
            .add_message_with(conversation, Role::Chef, text, tasks, answers, line)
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

impl Service {
    /// Message `id`.
    ///
    /// # Errors
    ///
    /// An unknown message, store failures.
    pub async fn message(&self, id: i64) -> Result<MessageRow, Error> {
        Ok(self.inner.store.message(id).await?)
    }

    /// Chef's latest message about `task`: where it presented the plan or the result
    /// the user may agree to (D-061).
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn presented(&self, task: &TaskId) -> Result<Option<MessageRow>, Error> {
        Ok(self.inner.store.presented(task.as_str()).await?)
    }

    /// The user's messages since `since` that Chef has not answered, oldest first.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn unanswered(
        &self,
        since: time::OffsetDateTime,
    ) -> Result<Vec<(ConversationRow, MessageRow)>, Error> {
        Ok(self.inner.store.unanswered(since).await?)
    }

    /// The tasks of a conversation that changed their status since `since`, with nothing
    /// of Chef's after it there, oldest first.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn untold(&self, since: time::OffsetDateTime) -> Result<Vec<Task>, Error> {
        Ok(self.inner.store.untold(since).await?)
    }

    /// Chef's latest question about `task` that the user has not answered (#629).
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn open_question(&self, task: &TaskId) -> Result<Option<MessageRow>, Error> {
        Ok(self.inner.store.open_question(task.as_str()).await?)
    }

    /// The files a git task changed on its branch, with line counts; empty for a task
    /// outside a repository or one that committed nothing yet.
    ///
    /// # Errors
    ///
    /// An unknown task, git failures.
    pub async fn changed_files(&self, id: &TaskId) -> Result<Vec<FileChange>, Error> {
        let t = self.inner.store.task(id).await?;
        let (Workspace::Git, Some(base), Some(branch)) =
            (t.workspace, t.base_commit.as_deref(), t.branch.as_deref())
        else {
            return Ok(Vec::new());
        };
        let repo = Repo::open(&t.repo_root)
            .await
            .map_err(|e| Error::Invalid(e.to_string()))?;
        repo.changed_files(base, branch)
            .await
            .map_err(|e| Error::Invalid(e.to_string()))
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
