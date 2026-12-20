//! Git over SSH (E06.9): the key lookup and the `git-upload-pack` / `git-receive-pack` commands of the
//! built-in SSH server. Both are adapters: every decision (which key is whose, which path is meant, who may
//! read or write it) is made by [`cove_core::git_ssh`] and [`cove_core::git_auth`], the same rules as for
//! git over HTTP; the work is done by the serving lane through [`cove_core::git_http`].
//!
//! The conversation is the library's stateful mode: the advertisement and the whole exchange travel on the
//! one channel. What the client sends (standard input) is forwarded through a small bounded queue, so a
//! slow pack generation slows the reading and memory stays flat; the answer is written to standard output
//! as it is produced, so a slow client slows the generation. The work is cancelled (the response stream is
//! dropped) when a write fails, when the client closes the channel or the connection, and when the server
//! shuts down.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use cove_core::git_http::{self, UploadRequest, body_from_stream};
use cove_core::git_ssh::{self, CommandError, GitCommand, GitService};
use cove_core::{Actor, Ctx, Error};
use futures_core::Stream;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::server::{
    BoxFuture, ExecChannel, ExecRequest, KeyOffer, SshAuthenticator, SshExecHandler, SshIdentity,
};

/// The key lookup of the SSH server, backed by the key service.
#[derive(Clone)]
pub struct KeyService {
    ctx: Ctx,
}

impl KeyService {
    /// A lookup that answers from the instance of `ctx`.
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx }
    }
}

impl SshAuthenticator for KeyService {
    fn authenticate_key<'a>(&'a self, offer: &'a KeyOffer) -> BoxFuture<'a, Option<SshIdentity>> {
        Box::pin(async move {
            let login = git_ssh::login(
                &self.ctx,
                &offer.fingerprint,
                offer.verified,
                Some(offer.remote.ip()),
            )
            .await?;
            Some(SshIdentity {
                actor: login.actor,
                name: login.name,
            })
        })
    }

    fn connection_ended<'a>(
        &'a self,
        remote: SocketAddr,
        attempted: bool,
        signed_in: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(git_ssh::connection_ended(
            &self.ctx,
            Some(remote.ip()),
            attempted,
            signed_in,
        ))
    }
}

/// Runs `git-upload-pack` and `git-receive-pack` for authenticated keys, refuses everything else.
#[derive(Clone)]
pub struct GitOverSsh {
    ctx: Ctx,
}

impl GitOverSsh {
    /// A handler that serves the repositories of the instance of `ctx`.
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx }
    }
}

/// The three pipes of a command and the signal that its client is gone. The built-in SSH server provides them
/// through [`ExecChannel`]; the external OpenSSH mode (E06.12) through the control socket.
pub trait ExecIo: Send {
    /// What the client sends (standard input).
    fn stdin(&mut self) -> Box<dyn AsyncRead + Send + Unpin + '_>;
    /// What goes to the client's standard output.
    fn stdout(&self) -> Box<dyn AsyncWrite + Send + Unpin>;
    /// What goes to the client's standard error.
    fn stderr(&self) -> Box<dyn AsyncWrite + Send + Unpin>;
    /// Cancelled when the client has gone or the server shuts down.
    fn closed_token(&self) -> CancellationToken;
}

impl ExecIo for ExecChannel {
    fn stdin(&mut self) -> Box<dyn AsyncRead + Send + Unpin + '_> {
        Box::new(ExecChannel::stdin(self))
    }
    fn stdout(&self) -> Box<dyn AsyncWrite + Send + Unpin> {
        Box::new(ExecChannel::stdout(self))
    }
    fn stderr(&self) -> Box<dyn AsyncWrite + Send + Unpin> {
        Box::new(ExecChannel::stderr(self))
    }
    fn closed_token(&self) -> CancellationToken {
        ExecChannel::closed_token(self)
    }
}

/// A git command to run for an authenticated actor.
#[derive(Clone, Debug)]
pub struct ExecJob {
    /// Who runs it.
    pub actor: Actor,
    /// The client's address, for logs.
    pub remote: SocketAddr,
    /// The command line as the client sent it (`git-receive-pack 'owner/repo'`).
    pub command: String,
    /// The `GIT_PROTOCOL` value (`version=2`).
    pub git_protocol: Option<String>,
}

/// Runs one git command (`git-upload-pack`, `git-receive-pack`, `git-upload-archive`) for `job.actor` on the
/// given pipes and returns its exit status. The decisions are those of [`cove_core::git_ssh`].
pub async fn serve_exec(ctx: &Ctx, job: ExecJob, io: &mut dyn ExecIo) -> u32 {
    cove_core::client::with_client_address(Some(job.remote.ip()), run(ctx, job, io)).await
}

impl SshExecHandler for GitOverSsh {
    fn exec<'a>(&'a self, request: ExecRequest, channel: &'a mut ExecChannel) -> BoxFuture<'a, u32> {
        Box::pin(async move {
            let job = ExecJob {
                actor: request.identity.actor,
                remote: request.remote,
                command: request.command,
                git_protocol: request.git_protocol,
            };
            serve_exec(&self.ctx, job, channel).await
        })
    }
}

fn say(channel: &dyn ExecIo, text: &str) -> impl std::future::Future<Output = ()> + Send + use<> {
    let mut stderr = channel.stderr();
    let text = text.to_owned();
    async move {
        let _ = stderr.write_all(text.as_bytes()).await;
        let _ = stderr.write_all(b"\n").await;
        let _ = stderr.flush().await;
    }
}

fn command_message(error: CommandError) -> &'static str {
    match error {
        CommandError::BadPath => "ferabido-cove: the repository must be given as owner/repository",
        _ => {
            "ferabido-cove: only git-upload-pack, git-receive-pack and git-upload-archive can be run over SSH"
        }
    }
}

fn access_message(error: &Error, service: GitService, actor: &Actor) -> &'static str {
    match error {
        Error::NotFound => "ferabido-cove: repository not found",
        Error::Forbidden => match service {
            GitService::ReceivePack if matches!(actor, Actor::DeployKey(_)) => {
                "ferabido-cove: this deploy key is read-only, you do not have write access to this repository"
            }
            GitService::ReceivePack => "ferabido-cove: you do not have write access to this repository",
            GitService::UploadPack | GitService::UploadArchive | GitService::LfsAuthenticate => {
                "ferabido-cove: access denied"
            }
        },
        Error::Conflict { .. } => "ferabido-cove: the repository is archived and read-only",
        Error::RateLimited { .. } => "ferabido-cove: too many requests, try again later",
        Error::DeadlineExceeded => "ferabido-cove: the server is busy, try again later",
        Error::Unauthenticated => "ferabido-cove: access denied",
        _ => "ferabido-cove: internal error",
    }
}

async fn run(ctx: &Ctx, request: ExecJob, channel: &mut dyn ExecIo) -> u32 {
    let command: GitCommand = match git_ssh::parse_command(&request.command) {
        Ok(command) => command,
        Err(error) => {
            say(&*channel, command_message(error)).await;
            return 1;
        }
    };
    let access = match git_ssh::authorize(ctx, &request.actor, &command).await {
        Ok(access) => access,
        Err(error) => {
            if matches!(error, Error::Internal) {
                tracing::error!(remote = %request.remote, "SSH access decision failed");
            }
            say(&*channel, access_message(&error, command.service, &request.actor)).await;
            return 1;
        }
    };

    if command.service == GitService::LfsAuthenticate {
        return run_lfs_authenticate(ctx, &request, &command, &access, channel).await;
    }
    if command.service == GitService::UploadArchive {
        return run_archive(ctx, &request, &command, channel).await;
    }
    let closed = channel.closed_token();
    let mut stdout = channel.stdout();
    let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(git_http::INPUT_CHANNEL_CHUNKS);
    let upload = UploadRequest::stateful(request.git_protocol.clone(), body_from_stream(Input(rx)));
    let start = async {
        match command.service {
            GitService::UploadPack => git_http::upload_pack(ctx, &access, upload).await,
            GitService::ReceivePack => git_http::receive_pack(ctx, &access, upload).await,
            GitService::UploadArchive | GitService::LfsAuthenticate => unreachable!("served separately"),
        }
    };
    let mut response = tokio::select! {
        result = start => match result {
            Ok(response) => response.into_stream(),
            Err(error) => {
                say(
                    channel,
                    access_message(&error, command.service, &request.actor),
                )
                .await;
                return 1;
            }
        },
        () = closed.cancelled() => return 1,
    };

    let mut stdin = channel.stdin();
    let forward = forward_stdin(&mut stdin, tx);
    tokio::pin!(forward);
    let mut forwarding = true;
    let mut status = 0;
    loop {
        tokio::select! {
            () = &mut forward, if forwarding => forwarding = false,
            item = next(&mut response) => match item {
                Some(Ok(chunk)) => {
                    // A failed write: the client is gone. Dropping the response cancels the work.
                    if stdout.write_all(&chunk).await.is_err() {
                        status = 1;
                        break;
                    }
                }
                Some(Err(error)) => {
                    tracing::debug!(remote = %request.remote, %error, "SSH git request failed");
                    status = 1;
                    break;
                }
                None => break,
            },
            () = closed.cancelled() => {
                status = 1;
                break;
            }
        }
    }
    drop(response);
    if status == 0 {
        let _ = stdout.flush().await;
    }
    status
}

/// Copies the client's standard input into the queue the serving lane reads, until the end of the input.
async fn forward_stdin(
    stdin: &mut (impl tokio::io::AsyncRead + Unpin),
    tx: mpsc::Sender<Result<Bytes, io::Error>>,
) {
    let mut buffer = vec![0_u8; git_http::CHUNK_BYTES];
    loop {
        match stdin.read(&mut buffer).await {
            Ok(0) => return,
            Ok(n) => {
                if tx.send(Ok(Bytes::copy_from_slice(&buffer[..n]))).await.is_err() {
                    // Nobody reads any more (the request ended).
                    return;
                }
            }
            Err(error) => {
                let _ = tx.send(Err(error)).await;
                return;
            }
        }
    }
}

async fn next<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    std::future::poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

/// The queue as the request body of the serving lane.
struct Input(mpsc::Receiver<Result<Bytes, io::Error>>);

impl Stream for Input {
    type Item = Result<Bytes, io::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

/// One pkt-line: `Some(payload)`, `None` for a flush packet or the end of the input.
async fn read_pkt(stdin: &mut (impl tokio::io::AsyncRead + Unpin)) -> io::Result<Option<Vec<u8>>> {
    let mut head = [0_u8; 4];
    stdin.read_exact(&mut head).await?;
    let len = std::str::from_utf8(&head)
        .ok()
        .and_then(|h| usize::from_str_radix(h, 16).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad pkt-line"))?;
    if len == 0 {
        return Ok(None);
    }
    if !(4..=65520).contains(&len) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad pkt-line length"));
    }
    let mut payload = vec![0_u8; len - 4];
    stdin.read_exact(&mut payload).await?;
    Ok(Some(payload))
}

fn pkt(band: Option<u8>, data: &[u8]) -> Vec<u8> {
    let mut out = format!("{:04x}", 4 + data.len() + usize::from(band.is_some())).into_bytes();
    if let Some(band) = band {
        out.push(band);
    }
    out.extend_from_slice(data);
    out
}

/// The most archive bytes in one sideband packet (65520 less the length, the band byte).
const SIDEBAND_DATA: usize = 65_515;

/// `git-upload-archive`: reads the `argument` lines, answers `ACK`, then sends the archive on sideband 1
/// (a refusal goes to band 3, progress is not sent).
async fn run_archive(ctx: &Ctx, request: &ExecJob, command: &GitCommand, channel: &mut dyn ExecIo) -> u32 {
    let closed = channel.closed_token();
    let mut arguments = Vec::new();
    let mut malformed = false;
    {
        let mut stdin = channel.stdin();
        loop {
            match read_pkt(&mut stdin).await {
                Ok(Some(line)) => {
                    let line = String::from_utf8_lossy(&line);
                    match line.trim_end_matches('\n').strip_prefix("argument ") {
                        Some(argument) if arguments.len() < 256 => arguments.push(argument.to_owned()),
                        _ => {
                            malformed = true;
                            break;
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => return 1,
            }
        }
    }
    if malformed {
        say(&*channel, "ferabido-cove: malformed git-upload-archive request").await;
        return 1;
    }
    let mut stdout = channel.stdout();
    let repo = cove_core::repos::RepoRef::name(command.owner.clone(), command.repo.clone());
    let refuse = |text: String| async move {
        let mut out = pkt(None, b"ACK");
        out.extend(b"0000");
        out.extend(pkt(Some(3), format!("{text}\n").as_bytes()));
        out.extend(b"0000");
        out
    };
    let input = match cove_core::archives::parse_remote_arguments(repo, &arguments) {
        Ok(input) => input,
        Err(text) => {
            let _ = stdout.write_all(&refuse(format!("fatal: {text}")).await).await;
            let _ = stdout.flush().await;
            return 1;
        }
    };
    let download = match cove_core::archives::open_archive(ctx, &request.actor, input).await {
        Ok(download) => download,
        Err(error) => {
            let text = match error {
                Error::NotFound => "fatal: no such ref or path",
                Error::Conflict { .. } => "fatal: the archive is too large",
                _ => "fatal: the archive could not be made",
            };
            let _ = stdout.write_all(&refuse(text.to_owned()).await).await;
            let _ = stdout.flush().await;
            return 1;
        }
    };
    let mut head = pkt(None, b"ACK");
    head.extend(b"0000");
    if stdout.write_all(&head).await.is_err() {
        return 1;
    }
    let mut stream = Box::pin(download.into_stream());
    loop {
        let item = tokio::select! {
            item = next(&mut stream) => item,
            () = closed.cancelled() => return 1,
        };
        match item {
            Some(Ok(chunk)) => {
                for part in chunk.chunks(SIDEBAND_DATA) {
                    if stdout.write_all(&pkt(Some(1), part)).await.is_err() {
                        return 1;
                    }
                }
            }
            Some(Err(_)) => {
                let _ = stdout
                    .write_all(&pkt(Some(3), b"fatal: reading the archive failed\n"))
                    .await;
                let _ = stdout.write_all(b"0000").await;
                return 1;
            }
            None => break,
        }
    }
    if stdout.write_all(b"0000").await.is_err() || stdout.flush().await.is_err() {
        return 1;
    }
    0
}

/// `git-lfs-authenticate <repository> <operation>`: one JSON line with the address of the LFS API and the
/// header of a short-lived token, as the git-lfs client expects it.
async fn run_lfs_authenticate(
    ctx: &Ctx,
    request: &ExecJob,
    command: &GitCommand,
    access: &cove_core::git_auth::GitAccess,
    channel: &mut dyn ExecIo,
) -> u32 {
    let Some(operation) = command.lfs_operation else {
        return 1;
    };
    match cove_core::lfs::authenticate(ctx, access, operation) {
        Ok(auth) => {
            let answer = serde_json::json!({
                "header": { "Authorization": format!("Bearer {}", auth.token.value) },
                "href": auth.href,
                "expires_in": auth.token.expires_in,
            });
            let mut stdout = channel.stdout();
            let line = format!("{answer}\n");
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                return 1;
            }
            0
        }
        Err(error) => {
            let text = match error {
                Error::Conflict { .. } => "ferabido-cove: Git LFS is not enabled on this server",
                _ => "ferabido-cove: internal error",
            };
            say(&*channel, text).await;
            tracing::debug!(remote = %request.remote, %error, "git-lfs-authenticate failed");
            1
        }
    }
}
