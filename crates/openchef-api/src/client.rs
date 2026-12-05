//! A client connection to the daemon.

use std::path::Path;

use openchef_runtime::linerpc::{self, Notification, Options};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;

use crate::transport::{Connection, dial};
use crate::{
    CODE_UNAUTHORIZED, CODE_VERSION_MISMATCH, Error, InitializeParams, InitializeResult,
    METHOD_INITIALIZE, METHOD_STATUS, METHOD_STOP, Status, TOKEN_FILE, VERSION,
};

/// One connection to the daemon.
#[derive(Debug)]
pub struct Client {
    connection: Connection,
    /// The daemon, from the handshake.
    pub daemon: InitializeResult,
}

impl Client {
    /// Connects as the user: the token is read from [`TOKEN_FILE`] beside the socket
    /// (D-048), then the version handshake runs.
    ///
    /// # Errors
    ///
    /// [`Error::NotRunning`], [`Error::VersionMismatch`], [`Error::OldDaemon`] (a
    /// daemon answers but there is no token file), [`Error::Unauthorized`] (the token
    /// file cannot be read, e.g. inside an agent's sandbox), or a failed call.
    pub async fn dial(socket: &Path, client: &str) -> Result<Self, Error> {
        let connection = dial(socket, Options::default()).await?;
        let token = match user_token(socket) {
            Ok(t) => t,
            Err(e) => {
                connection.shutdown();
                return Err(e);
            }
        };
        Self::handshake(connection, client, Some(token)).await
    }

    /// Connects without a token. Only a daemon from before tokens (R7.0) accepts it:
    /// `openchef daemon stop` uses it to stop one (#137).
    ///
    /// # Errors
    ///
    /// As [`Client::dial`]; [`Error::Unauthorized`] from a daemon that wants a token.
    pub async fn dial_without_token(socket: &Path, client: &str) -> Result<Self, Error> {
        let connection = dial(socket, Options::default()).await?;
        Self::handshake(connection, client, None).await
    }

    /// Connects with a task's ask-only token (`mcp ask-user`, D-048).
    ///
    /// # Errors
    ///
    /// As [`Client::dial`].
    pub async fn dial_with_token(
        socket: &Path,
        client: &str,
        token: String,
    ) -> Result<Self, Error> {
        let connection = dial(socket, Options::default()).await?;
        Self::handshake(connection, client, Some(token)).await
    }

    async fn handshake(
        connection: Connection,
        client: &str,
        token: Option<String>,
    ) -> Result<Self, Error> {
        let params = InitializeParams {
            version: VERSION.to_owned(),
            client: client.to_owned(),
            token,
        };
        let daemon = match connection
            .peer
            .call(METHOD_INITIALIZE, params, &CancellationToken::new())
            .await
        {
            Ok(d) => d,
            Err(linerpc::Error::Rpc { error, .. }) if error.code == CODE_VERSION_MISMATCH => {
                connection.shutdown();
                return Err(Error::VersionMismatch(error.message));
            }
            Err(linerpc::Error::Rpc { error, .. }) if error.code == CODE_UNAUTHORIZED => {
                connection.shutdown();
                return Err(Error::Unauthorized(error.message));
            }
            Err(e) => {
                connection.shutdown();
                return Err(e.into());
            }
        };
        Ok(Self { connection, daemon })
    }

    /// Invokes `method` and decodes its result.
    ///
    /// # Errors
    ///
    /// When the call fails or the result does not decode.
    pub async fn call<R: DeserializeOwned>(
        &self,
        method: &str,
        params: impl Serialize,
    ) -> Result<R, Error> {
        Ok(self
            .connection
            .peer
            .call(method, params, &CancellationToken::new())
            .await?)
    }

    /// The daemon's status.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn status(&self) -> Result<Status, Error> {
        self.call(METHOD_STATUS, serde_json::Value::Null).await
    }

    /// Asks the daemon to shut down. Returns once it accepted; it then stops its
    /// sessions and exits.
    ///
    /// # Errors
    ///
    /// When the call fails (other than the daemon closing the connection meanwhile).
    pub async fn stop(&self) -> Result<(), Error> {
        match self
            .call::<serde_json::Value>(METHOD_STOP, serde_json::Value::Null)
            .await
        {
            Ok(_) | Err(Error::Rpc(linerpc::Error::Closed { .. })) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The next server notification; `None` once the connection closed.
    pub async fn notification(&mut self) -> Option<Notification> {
        self.connection.notifications.recv().await
    }

    /// Fires when the daemon closes the connection.
    #[must_use]
    pub fn closed(&self) -> CancellationToken {
        self.connection.peer.closed()
    }

    /// Ends the connection.
    pub fn close(self) {
        self.connection.shutdown();
    }
}

/// The user's token beside `socket`.
fn user_token(socket: &Path) -> Result<String, Error> {
    let path = socket.with_file_name(TOKEN_FILE);
    std::fs::read_to_string(&path)
        .map(|t| t.trim().to_owned())
        .map_err(|e| {
            // The socket answered, so a daemon runs: one that writes no token is older
            // than tokens. A file that exists but cannot be read is another user's.
            if e.kind() == std::io::ErrorKind::NotFound {
                return Error::OldDaemon { token: path.clone() };
            }
            Error::Unauthorized(format!(
                "cannot read the daemon token {}: {e} (only the user who started the daemon can use it)",
                path.display()
            ))
        })
}
