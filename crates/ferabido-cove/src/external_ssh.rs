//! External OpenSSH mode (E06.12): git over SSH served by the host's `sshd` on port 22, with this program as
//! a client of the running server.
//!
//! ```text
//! sshd ── AuthorizedKeysCommand ──> ferabido-cove authorized-keys %u %t %k ──┐
//!   │                                                                      │ control socket
//!   └── command="ferabido-cove serv --fingerprint SHA256:..." ──> ferabido-cove serv ──┴──> server
//! ```
//!
//! Both subcommands are **client programs started by sshd**, not children of the server: the server never
//! starts anything. They talk to the running instance over the control socket ([`crate::control`]), so they
//! must run as the operating system user the server runs as (set `AuthorizedKeysCommandUser` to it, and
//! log in as that user, as with Gitea's `git` user).
//!
//! * `authorized-keys <user> <type> <key>` asks the server whether the key belongs to a user or a deploy key
//!   (`ssh_key`). If so it prints one `authorized_keys` line that forces `serv --fingerprint <fp>` and
//!   restricts the session (`restrict`). Unknown keys print nothing.
//! * `serv --fingerprint <fp>` reads `SSH_ORIGINAL_COMMAND` (`git-receive-pack 'owner/repo'`), sends it to the
//!   server (`ssh_exec`) and then relays the pack protocol: standard input goes to the server as raw bytes,
//!   the answer comes back in frames (`kind:u8`, `length:u32` big endian, data; kind 1 standard output,
//!   2 standard error, 3 the exit status as four bytes). The server decides everything (access, limits,
//!   protection, push rules) exactly as for its built-in SSH server; it trusts the fingerprint because the
//!   control socket is reachable only for its own operating system user and `sshd` verified the key.

use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;

use clap::Args;
use cove_core::Ctx;
use cove_core::git_ssh;
use cove_transport::ssh::{ExecIo, ExecJob, serve_exec};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;
use tokio_util::sync::{CancellationToken, PollSender};

use crate::admin::ops::{BAD_REQUEST, ErrorBody, FORBIDDEN};
use crate::config::Loaded;
use crate::control::{self, PROTOCOL_VERSION};

/// The operation that asks whether a key is known.
pub const SSH_KEY_OP: &str = "ssh_key";
/// The operation that turns the connection into a git session.
pub const SSH_EXEC_OP: &str = "ssh_exec";

const FRAME_STDOUT: u8 = 1;
const FRAME_STDERR: u8 = 2;
const FRAME_EXIT: u8 = 3;

/// `ferabido-cove authorized-keys <user> <type> <key>`: the arguments of sshd's `AuthorizedKeysCommand %u %t %k`.
#[derive(Debug, Args)]
pub struct AuthorizedKeysArgs {
    /// The login name (`%u`); informational, every login name is served alike.
    pub user: String,
    /// The key type (`%t`), for example `ssh-ed25519`.
    pub key_type: String,
    /// The key as base64 (`%k`).
    pub key: String,
}

/// `ferabido-cove serv --fingerprint <fp>`: started by sshd through the forced command.
#[derive(Debug, Args)]
pub struct ServArgs {
    /// The fingerprint of the authenticated key, `SHA256:...`.
    #[arg(long)]
    pub fingerprint: String,
}

// --- the protocol ----------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct KeyRequest {
    v: u32,
    op: String,
    key: String,
}

#[derive(Serialize, Deserialize)]
struct ExecRequest {
    v: u32,
    op: String,
    fingerprint: String,
    command: String,
    #[serde(default)]
    git_protocol: Option<String>,
    /// The client's address (the first word of `SSH_CONNECTION`).
    #[serde(default)]
    remote: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct Answer {
    v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ok: Option<AnswerOk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<ErrorBody>,
}

#[derive(Serialize, Deserialize, Default)]
struct AnswerOk {
    kind: String,
    #[serde(default)]
    known: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
}

fn answer(ok: Option<AnswerOk>, error: Option<ErrorBody>) -> Answer {
    Answer {
        v: PROTOCOL_VERSION,
        ok,
        error,
    }
}

async fn write_json<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, value: &T) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    w.write_all(&bytes).await?;
    w.flush().await
}

// --- the server end --------------------------------------------------------------------------------------

/// Answers `ssh_key`: `{"v":1,"op":"ssh_key","key":"ssh-ed25519 AAAA..."}`.
pub(crate) async fn handle_key(ctx: &Ctx, line: &[u8]) -> Answer2 {
    let Ok(request) = serde_json::from_slice::<KeyRequest>(line) else {
        return Answer2(answer(
            None,
            Some(ErrorBody::protocol(BAD_REQUEST, "expected `key`")),
        ));
    };
    let Some(fingerprint) = git_ssh::key_fingerprint(&request.key) else {
        return Answer2(answer(
            Some(AnswerOk {
                kind: SSH_KEY_OP.into(),
                known: false,
                fingerprint: None,
            }),
            None,
        ));
    };
    let known = git_ssh::login(ctx, &fingerprint, false, None).await.is_some();
    Answer2(answer(
        Some(AnswerOk {
            kind: SSH_KEY_OP.into(),
            known,
            fingerprint: Some(fingerprint),
        }),
        None,
    ))
}

/// An answer line, opaque to the control module.
pub(crate) struct Answer2(Answer);

impl Serialize for Answer2 {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

/// Serves `ssh_exec` on an accepted connection, which carries the git session from here on.
pub(crate) async fn serve_session(
    ctx: &Ctx,
    line: &[u8],
    mut reader: BufReader<OwnedReadHalf>,
    mut write: OwnedWriteHalf,
    shutdown: CancellationToken,
) {
    let Ok(request) = serde_json::from_slice::<ExecRequest>(line) else {
        let _ = write_json(
            &mut write,
            &answer(
                None,
                Some(ErrorBody::protocol(BAD_REQUEST, "bad ssh_exec request")),
            ),
        )
        .await;
        return;
    };
    let remote: std::net::SocketAddr = request
        .remote
        .as_deref()
        .and_then(|r| r.parse::<std::net::IpAddr>().ok())
        .map(|ip| std::net::SocketAddr::new(ip, 0))
        .unwrap_or_else(|| ([127, 0, 0, 1], 0).into());
    // sshd verified the signature; the control socket is for the server's own user only.
    let Some(login) = git_ssh::login(ctx, &request.fingerprint, true, Some(remote.ip())).await else {
        let _ = write_json(
            &mut write,
            &answer(None, Some(ErrorBody::protocol(FORBIDDEN, "the key is not known"))),
        )
        .await;
        return;
    };
    let ok = AnswerOk {
        kind: SSH_EXEC_OP.into(),
        known: true,
        fingerprint: None,
    };
    if write_json(&mut write, &answer(Some(ok), None)).await.is_err() {
        return;
    }
    let (tx, mut rx) = mpsc::channel::<(u8, Vec<u8>)>(16);
    let closed = shutdown.child_token();
    let pump_closed = closed.clone();
    let pump = tokio::spawn(async move {
        while let Some((kind, data)) = rx.recv().await {
            if write_frame(&mut write, kind, &data).await.is_err() {
                pump_closed.cancel();
                break;
            }
        }
        // Drain what is queued so the senders never block.
        while rx.recv().await.is_some() {}
        write
    });
    let mut io = SocketIo {
        stdin: &mut reader,
        tx: tx.clone(),
        closed: closed.clone(),
    };
    let job = ExecJob {
        actor: login.actor,
        remote,
        command: request.command,
        git_protocol: request.git_protocol,
    };
    let status = serve_exec(ctx, job, &mut io).await;
    drop(io);
    let _ = tx.send((FRAME_EXIT, status.to_be_bytes().to_vec())).await;
    drop(tx);
    if let Ok(mut write) = pump.await {
        let _ = write.shutdown().await;
    }
}

async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, kind: u8, data: &[u8]) -> std::io::Result<()> {
    let mut head = [0_u8; 5];
    head[0] = kind;
    head[1..].copy_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_be_bytes());
    w.write_all(&head).await?;
    w.write_all(data).await?;
    w.flush().await
}

struct SocketIo<'a> {
    stdin: &'a mut BufReader<OwnedReadHalf>,
    tx: mpsc::Sender<(u8, Vec<u8>)>,
    closed: CancellationToken,
}

impl ExecIo for SocketIo<'_> {
    fn stdin(&mut self) -> Box<dyn AsyncRead + Send + Unpin + '_> {
        Box::new(&mut *self.stdin)
    }
    fn stdout(&self) -> Box<dyn AsyncWrite + Send + Unpin> {
        Box::new(FrameWriter {
            kind: FRAME_STDOUT,
            tx: PollSender::new(self.tx.clone()),
        })
    }
    fn stderr(&self) -> Box<dyn AsyncWrite + Send + Unpin> {
        Box::new(FrameWriter {
            kind: FRAME_STDERR,
            tx: PollSender::new(self.tx.clone()),
        })
    }
    fn closed_token(&self) -> CancellationToken {
        self.closed.clone()
    }
}

struct FrameWriter {
    kind: u8,
    tx: PollSender<(u8, Vec<u8>)>,
}

impl AsyncWrite for FrameWriter {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        use std::task::Poll;
        match self.tx.poll_reserve(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(_)) => Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into())),
            Poll::Ready(Ok(())) => {
                let n = buf.len().min(60 * 1024);
                let kind = self.kind;
                match self.tx.send_item((kind, buf[..n].to_vec())) {
                    Ok(()) => Poll::Ready(Ok(n)),
                    Err(_) => Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into())),
                }
            }
        }
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

// --- the client end (the two subcommands) ----------------------------------------------------------------

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the async runtime: {e}"))
}

async fn connect(data_dir: &Path) -> Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf), String> {
    let socket = control::socket_path(data_dir);
    let stream = UnixStream::connect(&socket).await.map_err(|e| {
        format!(
            "the server's control socket {} cannot be reached ({e}); is it running as this user?",
            socket.display()
        )
    })?;
    let (read, write) = stream.into_split();
    Ok((BufReader::new(read), write))
}

async fn read_answer(reader: &mut BufReader<OwnedReadHalf>) -> Result<Answer, String> {
    let mut line = Vec::new();
    let n = reader
        .take(64 * 1024)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("the server closed the connection".into());
    }
    serde_json::from_slice(&line).map_err(|e| format!("the server's answer is not understood: {e}"))
}

/// Characters that cannot go into the `command="..."` option as they are.
fn plain_path(text: &str) -> bool {
    !text.is_empty()
        && !text
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\\' || c == '\'' || c.is_control())
}

/// The `authorized_keys` line for a known key.
pub fn authorized_line(exe: &str, data_dir: &str, fingerprint: &str, key_type: &str, key: &str) -> String {
    format!(
        "command=\"{exe} --data-dir {data_dir} serv --fingerprint {fingerprint}\",restrict {key_type} {key}"
    )
}

/// `ferabido-cove authorized-keys`.
pub fn authorized_keys_main(loaded: &Loaded, args: &AuthorizedKeysArgs) -> ExitCode {
    let data_dir = &loaded.settings.data_dir;
    let result = runtime().and_then(|rt| {
        rt.block_on(async {
            let (mut reader, mut write) = connect(data_dir).await?;
            let request = KeyRequest {
                v: PROTOCOL_VERSION,
                op: SSH_KEY_OP.into(),
                key: format!("{} {}", args.key_type, args.key),
            };
            write_json(&mut write, &request)
                .await
                .map_err(|e| e.to_string())?;
            let answer = read_answer(&mut reader).await?;
            if let Some(error) = answer.error {
                return Err(error.message.unwrap_or(error.code));
            }
            Ok(answer.ok)
        })
    });
    match result {
        Ok(Some(AnswerOk {
            known: true,
            fingerprint: Some(fp),
            ..
        })) => {
            let exe = std::env::current_exe()
                .ok()
                .and_then(|p| p.to_str().map(str::to_owned))
                .unwrap_or_else(|| "ferabido-cove".into());
            let dir = data_dir.to_string_lossy().into_owned();
            if !plain_path(&exe) || !plain_path(&dir) {
                let _ = writeln!(
                    std::io::stderr(),
                    "ferabido-cove: the program path or the data directory contains spaces or quotes, which authorized_keys cannot carry"
                );
                return ExitCode::FAILURE;
            }
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                authorized_line(&exe, &dir, &fp, &args.key_type, &args.key)
            );
            ExitCode::SUCCESS
        }
        Ok(_) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "ferabido-cove: {message}");
            ExitCode::FAILURE
        }
    }
}

/// `ferabido-cove serv`: the forced command of a key.
pub fn serv_main(loaded: &Loaded, args: &ServArgs) -> ExitCode {
    let command = std::env::var("SSH_ORIGINAL_COMMAND").unwrap_or_default();
    if command.trim().is_empty() {
        let _ = writeln!(
            std::io::stderr(),
            "ferabido-cove: interactive logins are not provided; use git over SSH"
        );
        return ExitCode::FAILURE;
    }
    let remote = std::env::var("SSH_CONNECTION")
        .ok()
        .and_then(|c| c.split_whitespace().next().map(str::to_owned));
    let request = ExecRequest {
        v: PROTOCOL_VERSION,
        op: SSH_EXEC_OP.into(),
        fingerprint: args.fingerprint.clone(),
        command,
        git_protocol: std::env::var("GIT_PROTOCOL").ok().filter(|v| !v.is_empty()),
        remote,
    };
    let data_dir = loaded.settings.data_dir.clone();
    let result = runtime().and_then(|rt| {
        let result = rt.block_on(relay(&data_dir, request));
        // A read of standard input may still block a thread of the runtime: do not wait for it.
        rt.shutdown_background();
        result
    });
    match result {
        Ok(status) => ExitCode::from(u8::try_from(status).unwrap_or(1)),
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "ferabido-cove: {message}");
            ExitCode::FAILURE
        }
    }
}

async fn relay(data_dir: &Path, request: ExecRequest) -> Result<u32, String> {
    let (mut reader, mut write) = connect(data_dir).await?;
    write_json(&mut write, &request)
        .await
        .map_err(|e| e.to_string())?;
    let answer = read_answer(&mut reader).await?;
    if let Some(error) = answer.error {
        return Err(error.message.unwrap_or(error.code));
    }
    tokio::spawn(async move {
        let mut stdin = tokio::io::stdin();
        let _ = tokio::io::copy(&mut stdin, &mut write).await;
        let _ = write.shutdown().await;
    });
    let mut stdout = tokio::io::stdout();
    let mut stderr = tokio::io::stderr();
    loop {
        let mut head = [0_u8; 5];
        if reader.read_exact(&mut head).await.is_err() {
            return Err("the server ended the session".into());
        }
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let mut data = vec![0_u8; len];
        reader.read_exact(&mut data).await.map_err(|e| e.to_string())?;
        match head[0] {
            FRAME_STDOUT => {
                stdout.write_all(&data).await.map_err(|e| e.to_string())?;
                stdout.flush().await.map_err(|e| e.to_string())?;
            }
            FRAME_STDERR => {
                let _ = stderr.write_all(&data).await;
                let _ = stderr.flush().await;
            }
            FRAME_EXIT => {
                let bytes: [u8; 4] = data
                    .as_slice()
                    .try_into()
                    .map_err(|_| "bad exit frame".to_owned())?;
                return Ok(u32::from_be_bytes(bytes));
            }
            _ => return Err("the server sent an unknown frame".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_authorized_keys_line_forces_serv_and_restricts_the_session() {
        let line = authorized_line(
            "/usr/bin/ferabido-cove",
            "/var/lib/cove",
            "SHA256:abc",
            "ssh-ed25519",
            "AAAA",
        );
        assert_eq!(
            line,
            "command=\"/usr/bin/ferabido-cove --data-dir /var/lib/cove serv --fingerprint SHA256:abc\",restrict ssh-ed25519 AAAA"
        );
    }

    #[test]
    fn paths_with_quotes_or_spaces_are_not_plain() {
        assert!(plain_path("/usr/bin/ferabido-cove"));
        assert!(!plain_path("/my dir/x"));
        assert!(!plain_path("/a\"b"));
    }
}
