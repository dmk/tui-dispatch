//! Snapshot collection and live debugger controls over a private Unix socket.
//!
//! Collection is independent of the server and never waits for a client. Each
//! request copies one consistent retained history; there is no per-action queue.
//! Peers negotiate before sending snapshots, incremental history, or controls.

use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use crate::control::{ControlSession, ControlStatus, DebugCommand};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::oneshot,
    task::{JoinHandle, JoinSet},
};

use crate::observe::DebugCollector;
use crate::protocol::{
    negotiate_version, HistoryResume, ProtocolError, SessionCursor, SUPPORTED_VERSIONS,
};

/// Maximum serialized snapshot size. Oversized replies close the connection.
pub const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum simultaneous clients, including clients that never send a request.
pub const MAX_CLIENTS: usize = 8;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const HELLO_REQUEST: u8 = 0;
const SNAPSHOT_REQUEST: u8 = 1;
const HISTORY_REQUEST: u8 = 3;
const CONTROL_REQUEST: u8 = 2;
const MAX_CONTROL_BYTES: usize = 4096;
const MAX_CONTROL_REPLY_BYTES: usize = MAX_CONTROL_BYTES * 2;

#[derive(Serialize, Deserialize)]
enum ControlReply {
    Accepted(ControlStatus),
    Rejected(String),
}

#[derive(Serialize, Deserialize)]
struct Hello {
    versions: Vec<u32>,
}

#[derive(Serialize, Deserialize)]
struct Welcome {
    version: u32,
    session_id: String,
}

/// Incremental dispatch history plus the latest independent UI telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebugUpdate {
    pub history: HistoryResume,
    pub components: Option<Vec<crate::debug::ComponentSnapshot>>,
    pub control: Option<ControlStatus>,
}

pub use crate::records::{DebugSnapshot, SnapshotOutcome, SnapshotRecord};

impl DebugSnapshot {
    fn collect(collector: &DebugCollector) -> Self {
        // One lock acquisition; derive state from the same history, rather than
        // racing a second read against concurrent dispatches.
        let history = collector.records();
        let state = history
            .last()
            .map(|record| &record.state)
            .unwrap_or_else(|| collector.initial_state())
            .clone();
        Self {
            state,
            history: history.into_iter().map(Into::into).collect(),
            components: collector.components(),
            control: collector.control_status(),
        }
    }
}

struct SocketPath {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl Drop for SocketPath {
    fn drop(&mut self) {
        // Never unlink a file/socket that has replaced our directory entry.
        if let Ok(metadata) = fs::symlink_metadata(&self.path) {
            if metadata.file_type().is_socket()
                && metadata.dev() == self.device
                && metadata.ino() == self.inode
            {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

/// An attachment server. Keep it alive alongside the app's runtime.
///
/// Binding never removes an existing entry, including a stale socket or symlink.
/// Use an absolute path in a directory owned by the app's user. The socket has
/// mode 0600; its containing directory should be private too. Dropping the server
/// aborts its worker and removes its owned path; `shutdown` also waits for all
/// connections to close. Neither operation disables collection.
pub struct DebugServer {
    worker: JoinHandle<io::Result<()>>,
    stop: Option<oneshot::Sender<()>>,
    _path: SocketPath,
}

impl DebugServer {
    /// Bind a new socket at `path`; requires a running Tokio runtime.
    pub async fn bind(path: impl AsRef<Path>, collector: DebugCollector) -> io::Result<Self> {
        // Resolve relative paths now so later working-directory changes cannot
        // redirect cleanup. Do not canonicalize the final (possibly existing) entry.
        let path = std::path::absolute(path)?;
        let listener = std::os::unix::net::UnixListener::bind(&path)?;
        let metadata = fs::symlink_metadata(&path)?;
        let guard = SocketPath {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        fs::set_permissions(&guard.path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let listener = UnixListener::from_std(listener)?;
        let (stop, stopped) = oneshot::channel();
        let worker = tokio::spawn(serve(listener, collector, stopped));
        Ok(Self {
            worker,
            stop: Some(stop),
            _path: guard,
        })
    }

    /// Stop accepting, close all clients, and remove the socket path.
    pub async fn shutdown(mut self) -> io::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        (&mut self.worker).await.map_err(io::Error::other)?
    }
}

impl Drop for DebugServer {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

async fn serve(
    listener: UnixListener,
    collector: DebugCollector,
    mut stopped: oneshot::Receiver<()>,
) -> io::Result<()> {
    let mut clients = JoinSet::new();
    let result = loop {
        tokio::select! {
            biased;
            _ = &mut stopped => break Ok(()),
            Some(_) = clients.join_next(), if !clients.is_empty() => {},
            connection = listener.accept() => {
                match connection {
                    Ok((stream, _)) if clients.len() < MAX_CLIENTS => {
                        let collector = collector.clone();
                        clients.spawn(async move { let _ = serve_client(stream, collector).await; });
                    }
                    Ok(_) => {}, // Drop excess connections; never queue snapshots for them.
                    Err(error) => break Err(error),
                }
            }
        }
    };
    clients.abort_all();
    while clients.join_next().await.is_some() {}
    result
}

// Stop serialization as soon as the frame limit is exceeded, rather than first
// allocating an arbitrarily large serialized reply. JSON cloning still scales
// with the app-configured history count and state size.
struct Frame(Vec<u8>);
impl Write for Frame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_SNAPSHOT_BYTES - self.0.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "debug snapshot exceeds frame limit",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Small inbound frames are separately bounded from snapshot-sized replies.
async fn read_json<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> io::Result<T> {
    let len = stream.read_u32().await? as usize;
    if len > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "debug frame exceeds limit",
        ));
    }
    bytes.resize(len, 0);
    stream.read_exact(bytes).await?;
    serde_json::from_slice(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

async fn write_frame(stream: &mut UnixStream, bytes: &[u8]) -> io::Result<()> {
    stream.write_u32(bytes.len() as u32).await?;
    stream.write_all(bytes).await
}

fn protocol_error(error: ProtocolError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

async fn serve_client(mut stream: UnixStream, collector: DebugCollector) -> io::Result<()> {
    let mut frame = Frame(Vec::new());
    let mut request_bytes = Vec::new();
    // Negotiation must finish before creating control-session ownership or
    // accepting any operational requests. Old unversioned peers fail explicitly.
    tokio::time::timeout(IO_TIMEOUT, async {
        if stream.read_u8().await? != HELLO_REQUEST {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected debug protocol hello",
            ));
        }
        let hello: Hello = read_json(&mut stream, &mut request_bytes, MAX_CONTROL_BYTES).await?;
        let reply = negotiate_version(&hello.versions, SUPPORTED_VERSIONS).map(|version| Welcome {
            version,
            session_id: collector.session_id().into(),
        });
        serde_json::to_writer(&mut frame, &reply)?;
        write_frame(&mut stream, &frame.0).await?;
        reply.map_err(protocol_error)?;
        Ok::<_, io::Error>(())
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "debug hello timed out"))??;
    let controls = ControlSession::new(collector.clone())?;
    loop {
        let request = stream.read_u8().await?;
        frame.0.clear();
        match request {
            SNAPSHOT_REQUEST => {
                let snapshot = DebugSnapshot::collect(&collector);
                serde_json::to_writer(&mut frame, &snapshot)?;
            }
            HISTORY_REQUEST => {
                let cursor: Option<SessionCursor> = tokio::time::timeout(
                    IO_TIMEOUT,
                    read_json(&mut stream, &mut request_bytes, MAX_CONTROL_BYTES),
                )
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "debug cursor timed out"))??;
                let reply = collector
                    .resume(cursor.as_ref())
                    .map(|history| DebugUpdate {
                        history,
                        components: collector.components(),
                        control: collector.control_status(),
                    });
                serde_json::to_writer(&mut frame, &reply)?;
            }
            CONTROL_REQUEST => {
                let command: DebugCommand = tokio::time::timeout(
                    IO_TIMEOUT,
                    read_json(&mut stream, &mut request_bytes, MAX_CONTROL_BYTES),
                )
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "debug command read timed out")
                })??;
                let reply = match controls.command(command) {
                    Ok(status) => ControlReply::Accepted(status),
                    Err(error) => ControlReply::Rejected(error.to_string()),
                };
                serde_json::to_writer(&mut frame, &reply)?;
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unknown debugger request",
                ))
            }
        }
        tokio::time::timeout(IO_TIMEOUT, write_frame(&mut stream, &frame.0))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "debugger write timed out"))??;
    }
}

/// Sequential debugger client. Reconnect by creating another client and pass
/// the last successful history cursor to `updates`.
///
/// Negotiation is lazy, on the first request. An I/O error, timeout, malformed
/// frame, or cancelled request invalidates the connection. Typed history/control
/// rejections leave it usable; inspect `io::Error::get_ref` for `ProtocolError`.
pub struct DebugClient {
    stream: UnixStream,
    ready: bool,
    bytes: Vec<u8>,
    versions: Vec<u32>,
    welcome: Option<Welcome>,
}

impl DebugClient {
    pub async fn connect(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::connect_with_versions(path, SUPPORTED_VERSIONS).await
    }

    /// Customize the version offer. The selected version must also be implemented
    /// by this client. Empty or disjoint offers receive a typed mismatch.
    pub async fn connect_with_versions(
        path: impl AsRef<Path>,
        versions: &[u32],
    ) -> io::Result<Self> {
        Ok(Self {
            stream: UnixStream::connect(path).await?,
            ready: true,
            bytes: Vec::new(),
            versions: versions.to_vec(),
            welcome: None,
        })
    }

    /// Selected protocol version, available after the first successful request.
    pub fn version(&self) -> Option<u32> {
        self.welcome.as_ref().map(|w| w.version)
    }
    pub fn session_id(&self) -> Option<&str> {
        self.welcome.as_ref().map(|w| w.session_id.as_str())
    }

    async fn request<T: serde::de::DeserializeOwned>(
        &mut self,
        request: u8,
        payload: Option<&[u8]>,
        limit: usize,
    ) -> io::Result<T> {
        if !self.ready {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "reconnect after an interrupted request",
            ));
        }
        self.ready = false;
        let result = tokio::time::timeout(IO_TIMEOUT, async {
            if self.welcome.is_none() {
                let hello = serde_json::to_vec(&Hello {
                    versions: self.versions.clone(),
                })?;
                self.stream.write_u8(HELLO_REQUEST).await?;
                write_frame(&mut self.stream, &hello).await?;
                let reply: Result<Welcome, ProtocolError> =
                    read_json(&mut self.stream, &mut self.bytes, MAX_CONTROL_BYTES).await?;
                let welcome = reply.map_err(protocol_error)?;
                if !self.versions.contains(&welcome.version)
                    || !SUPPORTED_VERSIONS.contains(&welcome.version)
                    || welcome.session_id.is_empty()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid debug welcome",
                    ));
                }
                self.welcome = Some(welcome);
            }
            self.stream.write_u8(request).await?;
            if let Some(payload) = payload {
                write_frame(&mut self.stream, payload).await?;
            }
            read_json(&mut self.stream, &mut self.bytes, limit).await
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "debugger request timed out"))?;
        self.ready = result.is_ok();
        result
    }

    /// Submit a live command. Dropping the connection releases its pause and
    /// highlight requests. Rejections leave the connection usable.
    pub async fn command(&mut self, command: DebugCommand) -> io::Result<ControlStatus> {
        let payload = serde_json::to_vec(&command)?;
        if payload.len() > MAX_CONTROL_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "debug command exceeds frame limit",
            ));
        }
        match self
            .request(CONTROL_REQUEST, Some(&payload), MAX_CONTROL_REPLY_BYTES)
            .await?
        {
            ControlReply::Accepted(status) => Ok(status),
            ControlReply::Rejected(error) => Err(io::Error::new(io::ErrorKind::Unsupported, error)),
        }
    }

    /// Request the full retained snapshot. For polling/reconnect use `updates`
    /// to avoid transferring unchanged records. All requests have a five-second
    /// deadline, including the initial negotiation.
    pub async fn snapshot(&mut self) -> io::Result<DebugSnapshot> {
        self.request(SNAPSHOT_REQUEST, None, MAX_SNAPSHOT_BYTES)
            .await
    }

    /// Receive records strictly after a session-scoped cursor. `None` requests
    /// available history from sequence zero, reporting any already-evicted prefix.
    /// Session mismatches and future cursors are typed errors and can be followed
    /// by a fresh `updates(None)` on the same connection.
    pub async fn updates(&mut self, cursor: Option<&SessionCursor>) -> io::Result<DebugUpdate> {
        let payload = serde_json::to_vec(&cursor)?;
        if payload.len() > MAX_CONTROL_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "debug cursor exceeds frame limit",
            ));
        }
        let reply: Result<DebugUpdate, ProtocolError> = self
            .request(HISTORY_REQUEST, Some(&payload), MAX_SNAPSHOT_BYTES)
            .await?;
        let update = reply.map_err(protocol_error)?;
        let history = &update.history;
        // Bound the client cache by validated retention metadata. A syntactically
        // valid but inconsistent reply must not advance a saved cursor.
        let after = crate::protocol::validate_cursor(
            &history.session_id,
            history.checkpoint.sequence,
            cursor,
        );
        let valid = after.is_ok_and(|after| {
            let expected_gap = crate::protocol::event_gap(after, history.retained_from);
            let mut previous = expected_gap
                .as_ref()
                .map(|gap| *gap.missing.end())
                .unwrap_or(after);
            let ordered = history.records.iter().all(|record| {
                let valid = previous.checked_add(1) == Some(record.sequence);
                previous = record.sequence;
                valid
            });
            self.session_id() == Some(history.session_id.as_str())
                && history.retained_from > 0
                && history.retained_from <= history.checkpoint.sequence.saturating_add(1)
                && history.gap == expected_gap
                && ordered
                && previous == history.checkpoint.sequence
        });
        if !valid {
            self.ready = false;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "inconsistent debug history reply",
            ));
        }
        Ok(update)
    }
}
