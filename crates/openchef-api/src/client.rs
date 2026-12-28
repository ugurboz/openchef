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
    pub(crate) connection: Connection,
    /// Ends every call in flight when it fires (see [`Client::cancel_calls_with`]).
    pub(crate) cancel: CancellationToken,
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
        Ok(Self {
            connection,
            cancel: CancellationToken::new(),
            daemon,
        })
    }

    /// Makes every call return [`Error::Rpc`] (`Cancelled`) once `token` fires, so a
    /// caller that stops is not held by a call the daemon is slow to answer.
    pub fn cancel_calls_with(&mut self, token: CancellationToken) {
        self.cancel = token;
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
        let answer = self
            .connection
            .peer
            .call(method, params, &self.cancel)
            .await;
        match answer {
            Err(linerpc::Error::Rpc { error, .. })
                if error.code == linerpc::CODE_METHOD_NOT_FOUND =>
            {
                Err(Error::UnknownMethod(method.to_owned()))
            }
            answer => Ok(answer?),
        }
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

#[cfg(all(test, any(unix, windows)))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use std::sync::Arc;
    use std::time::Duration;

    use openchef_runtime::linerpc::{self, Handler, Options};
    use tokio_util::sync::CancellationToken;

    use super::Client;
    use crate::transport::from_stream;
    use crate::{Error, InitializeResult, VERSION};

    #[cfg(unix)]
    use std::os::unix::net::UnixListener;
    #[cfg(windows)]
    use uds_windows::UnixListener;

    /// A daemon that answers the handshake and never answers anything else.
    /// A daemon that answers `initialize` and nothing else. It ends when the client
    /// closes or `done` fires (#299: on Windows a client's close may not reach it, and
    /// the test must not wait on that).
    fn silent_daemon(
        listener: UnixListener,
        done: CancellationToken,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let handler: Handler = Arc::new(|method, _, _| {
                Box::pin(async move {
                    if method == crate::METHOD_INITIALIZE {
                        Ok(serde_json::to_value(InitializeResult {
                            version: VERSION.to_owned(),
                            daemon_version: "test".to_owned(),
                            pid: 1,
                        })
                        .unwrap())
                    } else {
                        std::future::pending().await
                    }
                })
            });
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let connection = from_stream(
                    stream,
                    Options {
                        handler: Some(handler),
                        ..Options::default()
                    },
                )
                .unwrap();
                let closed = connection.peer.closed();
                tokio::select! {
                    () = closed.cancelled() => {}
                    () = done.cancelled() => {}
                }
            });
        })
    }

    /// #206: a caller that stops (the TUI quitting) is not held by a call the daemon
    /// never answers.
    #[tokio::test]
    async fn a_call_returns_when_its_cancel_token_fires() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("d.sock");
        let done = CancellationToken::new();
        let daemon = silent_daemon(UnixListener::bind(&socket).unwrap(), done.clone());
        let mut client = Client::dial_without_token(&socket, "test").await.unwrap();
        let stop = CancellationToken::new();
        client.cancel_calls_with(stop.clone());
        let call = tokio::spawn(async move {
            let got = client
                .call::<serde_json::Value>("slow", serde_json::Value::Null)
                .await;
            client.close();
            got
        });
        stop.cancel();
        let got = tokio::time::timeout(Duration::from_secs(10), call)
            .await
            .expect("the call ended on cancel")
            .unwrap();
        assert!(
            matches!(got, Err(Error::Rpc(linerpc::Error::Cancelled { .. }))),
            "{got:?}"
        );
        // Joined off the runtime: a blocking join here would stall the very runtime
        // the client's tasks run on (#299).
        done.cancel();
        tokio::time::timeout(
            Duration::from_secs(10),
            tokio::task::spawn_blocking(move || daemon.join()),
        )
        .await
        .expect("the daemon thread ends")
        .unwrap()
        .unwrap();
    }
}
