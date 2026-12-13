//! The local control socket (E14.1): `<data>/control.sock`, through which `rgit-cove admin ...`
//! administers a running instance.
//!
//! - **Life cycle.** The server creates the socket at start, inside the data directory (mode 0700), with
//!   mode 0600. A socket file left behind by a crash is replaced: the instance lock guarantees that no
//!   other server uses it. At shutdown the server stops accepting, lets every connection finish the request
//!   it is running (for at most the grace period), closes the connections and removes the file.
//! - **Who may connect.** Only processes of the operating system user the server runs as: the peer's uid
//!   (`SO_PEERCRED` and its equivalents, through tokio) must equal the owner of the socket file. Such a
//!   process could open the data directory itself, so the socket gives it nothing it could not take; its
//!   requests run as `Actor::System`, like the command line on a stopped instance
//!   (docs/concept/08-security.md, "Local administration").
//! - **Protocol, version 1.** One JSON object per line in each direction (UTF-8, ending in `\n`; a request
//!   at most [`MAX_REQUEST_BYTES`]). A request is `{"v":1,"op":"<operation>",...}`: the version and one of
//!   the closed set of [`AdminOp`]s with its arguments, for example
//!   `{"v":1,"op":"user_disable","user":"alice"}`. The answer is `{"v":1,"ok":{...}}` with an
//!   [`AdminOutput`], or `{"v":1,"error":{...}}` with an [`ErrorBody`]. A connection may send several
//!   requests; each is answered before the next is read.
//! - **Protocol errors.** A request of another version is answered with `unsupported_version` (the answer
//!   carries the server's version in `v`), a line that is no request with `bad_request`; the connection
//!   stays open. A line over the limit is answered with `bad_request` and the connection is closed.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use cove_core::Ctx;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::admin::ops::{self, AdminOp, AdminOutput, BAD_REQUEST, ErrorBody, FORBIDDEN, UNSUPPORTED_VERSION};

/// The name of the socket file inside the data directory.
pub const SOCKET_FILE: &str = "control.sock";
/// The version of the protocol this binary speaks.
pub const PROTOCOL_VERSION: u32 = 1;
/// The longest request line, in bytes.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// The longest answer line the client reads, in bytes.
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// The control socket of the instance with data directory `data_dir`.
pub fn socket_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SOCKET_FILE)
}

/// A request line: the protocol version and the operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The protocol version, [`PROTOCOL_VERSION`].
    pub v: u32,
    /// The operation and its arguments, as fields of the same object.
    #[serde(flatten)]
    pub op: AdminOp,
}

/// An answer line: the server's protocol version and either the result or the error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    /// The server's protocol version.
    pub v: u32,
    /// The result of the operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<AdminOutput>,
    /// Why the operation failed or the request was refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
}

impl Response {
    fn new(result: Result<AdminOutput, ErrorBody>) -> Self {
        let (ok, error) = match result {
            Ok(output) => (Some(output), None),
            Err(error) => (None, Some(error)),
        };
        Self {
            v: PROTOCOL_VERSION,
            ok,
            error,
        }
    }
}

/// The server end: accepts connections on the socket and runs their requests through the services.
#[derive(Debug)]
pub(crate) struct ControlServer {
    path: PathBuf,
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<JoinSet<()>>>,
}

impl ControlServer {
    /// Creates the socket in `data_dir` (replacing a stale one) and starts accepting on a background task.
    /// The caller holds the data directory's lock.
    pub(crate) fn start(data_dir: &Path, ctx: Ctx) -> io::Result<ControlServer> {
        let path = socket_path(data_dir);
        match fs::remove_file(&path) {
            Ok(()) => tracing::info!(path = %path.display(), "replaced a stale control socket"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(&path)?;
        // The directory (0700) already keeps others out; the mode and the peer check are a second wall.
        let owner = fs::set_permissions(&path, Permissions::from_mode(0o600))
            .and_then(|()| fs::metadata(&path))
            .map(|meta| meta.uid());
        let owner = match owner {
            Ok(owner) => owner,
            Err(error) => {
                let _ = fs::remove_file(&path);
                return Err(error);
            }
        };
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(accept(listener, ctx, owner, stopped));
        Ok(ControlServer {
            path,
            stop,
            task: Some(task),
        })
    }

    /// Stops accepting, waits at most `grace` for the requests in flight, closes the connections and
    /// removes the socket file.
    pub(crate) async fn shutdown(mut self, grace: Duration) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take()
            && let Ok(mut connections) = task.await
            && tokio::time::timeout(grace, async { while connections.join_next().await.is_some() {} })
                .await
                .is_err()
        {
            tracing::warn!(
                open = connections.len(),
                "control requests still running at shutdown"
            );
            connections.abort_all();
        }
        // Dropping `self` removes the file.
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            // Dropping the task's connection set aborts the connections.
            task.abort();
        }
        if let Err(error) = fs::remove_file(&self.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(path = %self.path.display(), error = %error, "cannot remove the control socket");
        }
    }
}

/// Accepts connections until the stop signal; returns the connections still open.
async fn accept(
    listener: UnixListener,
    ctx: Ctx,
    owner: u32,
    mut stopped: watch::Receiver<bool>,
) -> JoinSet<()> {
    let mut connections = JoinSet::new();
    let signal = stopped.clone();
    loop {
        let accepted = tokio::select! {
            _ = stopped.wait_for(|stop| *stop) => break,
            accepted = listener.accept() => accepted,
            Some(_) = connections.join_next(), if !connections.is_empty() => continue,
        };
        match accepted {
            Ok((stream, _)) => {
                connections.spawn(serve(stream, ctx.clone(), owner, signal.clone()));
            }
            Err(error) => {
                tracing::warn!(error = %error, "control socket: cannot accept a connection");
                // For example too many open files: do not spin.
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    connections
}

/// Serves one connection: checks the peer, then answers request lines until the end of the input, an
/// error or the stop signal (which is noticed between requests).
async fn serve(mut stream: UnixStream, ctx: Ctx, owner: u32, mut stopped: watch::Receiver<bool>) {
    match stream.peer_cred() {
        Ok(peer) if peer.uid() == owner => {}
        Ok(peer) => {
            tracing::warn!(
                peer_uid = peer.uid(),
                "control socket: refused a connection of another operating system user"
            );
            let refused = Response::new(Err(ErrorBody::protocol(
                FORBIDDEN,
                "the control socket accepts only the operating system user the server runs as",
            )));
            let _ = write_line(&mut stream, &refused).await;
            return;
        }
        Err(error) => {
            tracing::warn!(error = %error, "control socket: cannot read the peer's credentials");
            return;
        }
    }

    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = tokio::select! {
            _ = stopped.wait_for(|stop| *stop) => break,
            read = read_line(&mut reader, &mut line, MAX_REQUEST_BYTES) => read,
        };
        let response = match read {
            Ok(Line::End) | Err(_) => break,
            Ok(Line::TooLong) => {
                let too_long = Response::new(Err(ErrorBody::protocol(
                    BAD_REQUEST,
                    format!("a request may be at most {MAX_REQUEST_BYTES} bytes long"),
                )));
                let _ = write_line(&mut write, &too_long).await;
                break;
            }
            Ok(Line::Complete) => handle(&ctx, &line).await,
        };
        if write_line(&mut write, &response).await.is_err() {
            break;
        }
    }
}

/// Answers one request line.
async fn handle(ctx: &Ctx, line: &[u8]) -> Response {
    #[derive(Deserialize)]
    struct Version {
        v: u32,
    }
    let Ok(Version { v }) = serde_json::from_slice::<Version>(line) else {
        return Response::new(Err(ErrorBody::protocol(
            BAD_REQUEST,
            "expected a JSON object with the protocol version `v`",
        )));
    };
    if v != PROTOCOL_VERSION {
        return Response::new(Err(ErrorBody::protocol(
            UNSUPPORTED_VERSION,
            format!("this server speaks version {PROTOCOL_VERSION} of the control protocol, not {v}"),
        )));
    }
    let request = match serde_json::from_slice::<Request>(line) {
        Ok(request) => request,
        // The parser's message goes back to the local client only, never into the log: it may quote a
        // value of the request.
        Err(error) => return Response::new(Err(ErrorBody::protocol(BAD_REQUEST, error.to_string()))),
    };
    let op = request.op.name();
    let result = ops::execute(ctx, request.op).await;
    match &result {
        Ok(_) => tracing::info!(op, "control request"),
        Err(error) => tracing::info!(op, error = %error.code, "control request failed"),
    }
    Response::new(result)
}

/// How a line read ended.
enum Line {
    /// A line (with its `\n`, or the last bytes before the end of the input).
    Complete,
    /// The end of the input, nothing read.
    End,
    /// More than the limit without a `\n`.
    TooLong,
}

async fn read_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    line: &mut Vec<u8>,
    limit: usize,
) -> io::Result<Line> {
    let read = reader.take(limit as u64 + 1).read_until(b'\n', line).await?;
    Ok(if read == 0 {
        Line::End
    } else if line.len() > limit && line.last() != Some(&b'\n') {
        Line::TooLong
    } else {
        Line::Complete
    })
}

async fn write_line<W: AsyncWrite + Unpin, T: Serialize>(writer: &mut W, value: &T) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

/// Why a call over the control socket failed (the operation's own errors are an [`ErrorBody`]).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ClientError {
    /// The socket could not be written or read.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The server closed the connection without an answer.
    #[error("the server closed the connection without an answer")]
    Closed,
    /// The answer is no control protocol response.
    #[error("the server's answer is not a control protocol response: {0}")]
    BadResponse(String),
}

/// The client end: one connection to a running instance's control socket.
#[derive(Debug)]
pub struct ControlClient {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl ControlClient {
    /// Connects to the socket at `path` ([`socket_path`]).
    pub async fn connect(path: &Path) -> io::Result<ControlClient> {
        let (read, writer) = UnixStream::connect(path).await?.into_split();
        Ok(ControlClient {
            reader: BufReader::new(read),
            writer,
        })
    }

    /// Sends one operation and waits for its answer.
    pub async fn call(&mut self, op: AdminOp) -> Result<Result<AdminOutput, ErrorBody>, ClientError> {
        let request = Request {
            v: PROTOCOL_VERSION,
            op,
        };
        write_line(&mut self.writer, &request).await?;
        let mut line = Vec::new();
        match read_line(&mut self.reader, &mut line, MAX_RESPONSE_BYTES).await? {
            Line::Complete => {}
            Line::End => return Err(ClientError::Closed),
            Line::TooLong => return Err(ClientError::BadResponse("the answer is too long".into())),
        }
        let response: Response =
            serde_json::from_slice(&line).map_err(|e| ClientError::BadResponse(e.to_string()))?;
        match response {
            Response {
                error: Some(error), ..
            } => Ok(Err(error)),
            Response { ok: Some(output), .. } => Ok(Ok(output)),
            Response { .. } => Err(ClientError::BadResponse("neither a result nor an error".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_flat_versioned_objects() {
        let request = Request {
            v: PROTOCOL_VERSION,
            op: AdminOp::UserSetAdmin {
                user: "alice".into(),
                admin: false,
            },
        };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(
            json,
            r#"{"v":1,"op":"user_set_admin","user":"alice","admin":false}"#
        );
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), request);
    }

    #[test]
    fn responses_carry_a_result_or_an_error() {
        let ok = Response::new(Ok(AdminOutput::PasswordSet { user: "alice".into() }));
        assert_eq!(
            serde_json::to_string(&ok).unwrap(),
            r#"{"v":1,"ok":{"kind":"password_set","user":"alice"}}"#
        );
        let error = Response::new(Err(ErrorBody::protocol(BAD_REQUEST, "x")));
        assert_eq!(
            serde_json::to_string(&error).unwrap(),
            r#"{"v":1,"error":{"code":"bad_request","message":"x"}}"#
        );
    }
}
