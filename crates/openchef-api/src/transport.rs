//! A JSON-RPC peer over the daemon's local socket: blocking reads on the peer's reader
//! thread, writes on a writer thread in the order they were awaited.

use std::io;
use std::path::Path;
use std::sync::mpsc;
use std::thread;

use openchef_runtime::BoxFuture;
use openchef_runtime::linerpc::{LineSink, Notifications, Options, Peer};
use tokio::sync::oneshot;

use crate::Error;

type Line = (Vec<u8>, oneshot::Sender<io::Result<()>>);

/// Writes lines to a stream from one thread, so the order of awaited sends holds.
pub struct SocketSink {
    tx: mpsc::Sender<Line>,
}

impl std::fmt::Debug for SocketSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketSink").finish_non_exhaustive()
    }
}

impl SocketSink {
    /// Starts the writer thread for `stream`.
    ///
    /// # Errors
    ///
    /// When the thread cannot be started.
    pub fn start(mut stream: impl io::Write + Send + 'static) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Line>();
        thread::Builder::new()
            .name("openchef-socket-writer".to_owned())
            .spawn(move || {
                for (mut line, done) in rx {
                    line.push(b'\n');
                    let result = stream.write_all(&line).and_then(|()| stream.flush());
                    let failed = result.is_err();
                    drop(done.send(result));
                    if failed {
                        return;
                    }
                }
            })?;
        Ok(Self { tx })
    }
}

impl LineSink for SocketSink {
    fn send_line(&self, line: Vec<u8>) -> BoxFuture<'static, io::Result<()>> {
        let (done, result) = oneshot::channel();
        let sent = self.tx.send((line, done));
        Box::pin(async move {
            if sent.is_err() {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "connection closed",
                ));
            }
            result.await.unwrap_or_else(|_| {
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "connection closed",
                ))
            })
        })
    }
}

/// The daemon socket's stream: a Unix domain socket.
#[cfg(unix)]
pub type Stream = std::os::unix::net::UnixStream;
/// The daemon socket's stream: an `AF_UNIX` socket, which neither std nor tokio offers
/// on Windows (S3, `docs/research/s3-windows.md` Part C).
#[cfg(windows)]
pub type Stream = uds_windows::UnixStream;

/// An open connection: the peer and a handle to shut the socket down.
pub struct Connection {
    /// The JSON-RPC peer.
    pub peer: Peer,
    /// Server notifications, in order.
    pub notifications: Notifications,
    #[cfg(any(unix, windows))]
    stream: Stream,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// Closes both directions; the peer's reader then ends.
    pub fn shutdown(&self) {
        // Shutting down an already closed socket fails harmlessly.
        #[cfg(any(unix, windows))]
        drop(self.stream.shutdown(std::net::Shutdown::Both));
    }
}

/// Wraps an accepted or dialled stream in a peer.
///
/// # Errors
///
/// When the stream cannot be cloned or the writer thread not started.
#[cfg(any(unix, windows))]
pub fn from_stream(stream: Stream, options: Options) -> io::Result<Connection> {
    stream.set_nonblocking(false)?;
    let reader = stream.try_clone()?;
    let writer = stream.try_clone()?;
    let (peer, notifications) = Peer::new(
        reader,
        std::sync::Arc::new(SocketSink::start(writer)?),
        options,
    );
    Ok(Connection {
        peer,
        notifications,
        stream,
    })
}

/// Connects to the daemon's socket.
///
/// # Errors
///
/// [`Error::NotRunning`] when nothing listens there; [`Error::Unsupported`] on other
/// platforms.
pub async fn dial(socket: &Path, options: Options) -> Result<Connection, Error> {
    // Checked first: a missing socket file surfaces as different errors per OS.
    if !socket.exists() {
        return Err(Error::NotRunning);
    }
    #[cfg(any(unix, windows))]
    {
        let path = socket.to_path_buf();
        let stream = tokio::task::spawn_blocking(move || Stream::connect(path))
            .await
            .map_err(|e| Error::Io {
                context: "connect task".into(),
                source: io::Error::other(e),
            })?
            .map_err(|e| {
                if nothing_listens(&e) {
                    Error::NotRunning
                } else {
                    Error::Io {
                        context: format!("connect {}", socket.display()),
                        source: e,
                    }
                }
            })?;
        from_stream(stream, options).map_err(|e| Error::Io {
            context: "open connection".into(),
            source: e,
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        drop(options);
        Err(Error::Unsupported)
    }
}

/// `WSAEINVAL`: Windows' answer to a connect while a starting daemon replaces the
/// socket file (removes the stale one and binds anew), #189.
const WSAEINVAL: i32 = 10022;

/// Whether a failed connect means no daemon listens at the socket. Windows reports a
/// stale socket file as `WSAECONNREFUSED` as well (S3), and a file being replaced as
/// `WSAEINVAL`; a dial then must say "not running", so a caller waiting for a starting
/// daemon keeps waiting instead of failing.
fn nothing_listens(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    ) || (cfg!(windows) && e.raw_os_error() == Some(WSAEINVAL))
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::nothing_listens;

    #[test]
    fn a_missing_or_refusing_socket_means_nothing_listens() {
        for kind in [io::ErrorKind::NotFound, io::ErrorKind::ConnectionRefused] {
            assert!(nothing_listens(&io::Error::from(kind)), "{kind:?}");
        }
        assert!(!nothing_listens(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
    }

    /// #189: a connect racing a starting daemon's remove-and-bind of the socket file
    /// fails with `WSAEINVAL` (about 1 in 50 connects in a tight loop locally).
    #[cfg(windows)]
    #[test]
    fn a_socket_file_being_replaced_means_nothing_listens() {
        assert!(nothing_listens(&io::Error::from_raw_os_error(10022)));
    }
}
