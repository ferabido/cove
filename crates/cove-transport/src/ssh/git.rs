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
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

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

impl SshExecHandler for GitOverSsh {
    fn exec<'a>(&'a self, request: ExecRequest, channel: &'a mut ExecChannel) -> BoxFuture<'a, u32> {
        Box::pin(async move {
            // Events and log entries of this command carry the client's address.
            let address = Some(request.remote.ip());
            cove_core::client::with_client_address(address, run(&self.ctx, request, channel)).await
        })
    }
}

async fn say(channel: &ExecChannel, text: &str) {
    let mut stderr = channel.stderr();
    let _ = stderr.write_all(text.as_bytes()).await;
    let _ = stderr.write_all(b"\n").await;
    let _ = stderr.flush().await;
}

fn command_message(error: CommandError) -> &'static str {
    match error {
        CommandError::Archive => "rgit-cove: git-upload-archive is not supported over SSH",
        CommandError::BadPath => "rgit-cove: the repository must be given as owner/repository",
        _ => "rgit-cove: only git-upload-pack and git-receive-pack can be run over SSH",
    }
}

fn access_message(error: &Error, service: GitService, actor: &Actor) -> &'static str {
    match error {
        Error::NotFound => "rgit-cove: repository not found",
        Error::Forbidden => match service {
            GitService::ReceivePack if matches!(actor, Actor::DeployKey(_)) => {
                "rgit-cove: this deploy key is read-only, you do not have write access to this repository"
            }
            GitService::ReceivePack => "rgit-cove: you do not have write access to this repository",
            GitService::UploadPack => "rgit-cove: access denied",
        },
        Error::Conflict { .. } => "rgit-cove: the repository is archived and read-only",
        Error::RateLimited { .. } => "rgit-cove: too many requests, try again later",
        Error::DeadlineExceeded => "rgit-cove: the server is busy, try again later",
        Error::Unauthenticated => "rgit-cove: access denied",
        _ => "rgit-cove: internal error",
    }
}

async fn run(ctx: &Ctx, request: ExecRequest, channel: &mut ExecChannel) -> u32 {
    let command: GitCommand = match git_ssh::parse_command(&request.command) {
        Ok(command) => command,
        Err(error) => {
            say(channel, command_message(error)).await;
            return 1;
        }
    };
    let access = match git_ssh::authorize(ctx, &request.identity.actor, &command).await {
        Ok(access) => access,
        Err(error) => {
            if matches!(error, Error::Internal) {
                tracing::error!(remote = %request.remote, "SSH access decision failed");
            }
            say(
                channel,
                access_message(&error, command.service, &request.identity.actor),
            )
            .await;
            return 1;
        }
    };

    let closed = channel.closed_token();
    let mut stdout = channel.stdout();
    let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(git_http::INPUT_CHANNEL_CHUNKS);
    let upload = UploadRequest::stateful(request.git_protocol.clone(), body_from_stream(Input(rx)));
    let start = async {
        match command.service {
            GitService::UploadPack => git_http::upload_pack(ctx, &access, upload).await,
            GitService::ReceivePack => git_http::receive_pack(ctx, &access, upload).await,
        }
    };
    let mut response = tokio::select! {
        result = start => match result {
            Ok(response) => response.into_stream(),
            Err(error) => {
                say(
                    channel,
                    access_message(&error, command.service, &request.identity.actor),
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
