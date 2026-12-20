//! The accept loop, the per-connection handler and the plug-in points of the SSH server.

use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cove_core::Actor;
use russh::keys::ssh_key::{Algorithm, HashAlg, PublicKey};
use russh::server::{Auth, Config, Handler, Msg, PublicKeyOffer, Session, VerifiedPublicKey};
use russh::{
    Channel, ChannelId, ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Disconnect, MethodKind, MethodSet,
    Preferred, cipher, kex, mac,
};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::hostkeys::{HostKeyError, HostKeys};
use super::limits::Limiter;

/// A boxed future, the return type of the plug-in traits (which are used as trait objects).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The most session channels open at once on one connection. Git needs one; clients that multiplex
/// (`ControlMaster`) open a few.
const MAX_CHANNELS: usize = 10;
/// The most `env` requests accepted per channel (the interesting one is `GIT_PROTOCOL`).
const MAX_ENV_REQUESTS: usize = 8;
/// The longest command line accepted in an `exec` request, in bytes.
const MAX_COMMAND_BYTES: usize = 16 * 1024;
/// The longest `GIT_PROTOCOL` value accepted, in bytes (it is `version=2` in practice).
const MAX_GIT_PROTOCOL_BYTES: usize = 256;

/// What the SSH server needs to know.
#[derive(Debug, Clone)]
pub struct SshConfig {
    /// Address and port to listen on (port 0 picks a free port).
    pub listen: SocketAddr,
    /// Directory of the host keys (`<data>/ssh`).
    pub host_key_dir: PathBuf,
    /// Also use an RSA host key (for clients that cannot do Ed25519).
    pub rsa_host_key: bool,
    /// The most connections open at once.
    pub max_connections: usize,
    /// The most connections open at once from one client address (IPv6: one `/64` network).
    pub max_connections_per_address: usize,
    /// Time a client has from connecting to a finished authentication.
    pub auth_timeout: Duration,
    /// Time after which a connection without traffic is closed.
    pub idle_timeout: Duration,
    /// Authentication attempts a client may make on one connection.
    pub max_auth_attempts: usize,
    /// Every refused authentication attempt takes at least this long to be answered (slows guessing).
    pub auth_rejection_delay: Duration,
    /// Time open connections get at shutdown before they are cut.
    pub shutdown_grace: Duration,
}

impl SshConfig {
    /// A configuration with the production defaults for `listen` and `host_key_dir`.
    pub fn new(listen: SocketAddr, host_key_dir: impl Into<PathBuf>) -> Self {
        Self {
            listen,
            host_key_dir: host_key_dir.into(),
            rsa_host_key: false,
            max_connections: 100,
            max_connections_per_address: 10,
            auth_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(600),
            max_auth_attempts: 6,
            auth_rejection_delay: Duration::from_secs(1),
            shutdown_grace: Duration::from_secs(5),
        }
    }
}

/// A public key a client presents, as the server tells the [`SshAuthenticator`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyOffer {
    /// The user name the client logs in with (`git` for `git@host`); informational, not an account.
    pub login: String,
    /// The key algorithm, for example `ssh-ed25519` or `ssh-rsa`.
    pub algorithm: String,
    /// The SHA-256 fingerprint in the usual notation, `SHA256:<base64 without padding>`.
    pub fingerprint: String,
    /// The public key as one OpenSSH line without comment (`ssh-ed25519 AAAA...`), the form
    /// `authorized_keys` and `cove_core::ssh_keys` use.
    pub public_key: String,
    /// The client's address.
    pub remote: SocketAddr,
    /// `false` while the client only offers the key (the signature is not checked yet), `true` once it
    /// proved it holds the key. Only a verified key may be recorded as used or count as a sign-in.
    pub verified: bool,
}

/// Who a key belongs to, the answer of the [`SshAuthenticator`].
#[derive(Debug, Clone)]
pub struct SshIdentity {
    /// The actor the session acts as; what [`ExecRequest::identity`] later carries.
    pub actor: Actor,
    /// The user's name, for the greeting.
    pub name: String,
}

/// The one function the server asks about keys: which user, if any, owns this public key.
///
/// The key service implements it (E06.8 wires it at integration). It is called twice per login at most:
/// once when the client offers the key and once after the signature checked out, so a key removed in
/// between does not get in.
pub trait SshAuthenticator: Send + Sync + 'static {
    /// The owner of the offered key, or `None` for an unknown key (the client is told only that the key
    /// was refused).
    fn authenticate_key<'a>(&'a self, offer: &'a KeyOffer) -> BoxFuture<'a, Option<SshIdentity>>;

    /// A connection that got past the handshake has ended. `attempted` tells whether the client offered
    /// or presented any key, `signed_in` whether one was accepted. The sign-in throttle counts a
    /// connection that tried and never signed in as one failure (a client that offers many keys before
    /// the right one is not penalised for each offer). The default does nothing.
    fn connection_ended<'a>(
        &'a self,
        _remote: SocketAddr,
        _attempted: bool,
        _signed_in: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// A command an authenticated client asked to run (`ssh host <command>`), with what the server knows.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ExecRequest {
    /// Who the key belongs to.
    pub identity: SshIdentity,
    /// The fingerprint of the key the client authenticated with.
    pub fingerprint: String,
    /// The login name the client used.
    pub login: String,
    /// The client's address.
    pub remote: SocketAddr,
    /// The raw command line, as the client sent it (UTF-8, at most 16 KiB). Parsing and quoting are the
    /// handler's job (E06.9 for the git commands).
    pub command: String,
    /// The value of the `GIT_PROTOCOL` environment variable the client sent on this channel before the
    /// command (`version=2`), the way git asks for protocol v2; `None` when it sent none.
    pub git_protocol: Option<String>,
}

/// The data channel of one command: standard input from the client, standard output and error to it.
///
/// The server sends the exit status, end of file and the close when [`SshExecHandler::exec`] returns.
#[derive(Debug)]
pub struct ExecChannel {
    read: ChannelReadHalf,
    /// What the pump consumed before the command took the channel over.
    early: Early,
    write: ChannelWriteHalf<Msg>,
    closed: CancellationToken,
}

impl ExecChannel {
    /// What the client sends (the command's standard input).
    pub fn stdin(&mut self) -> impl AsyncRead + '_ {
        let early = std::io::Cursor::new(std::mem::take(&mut self.early.data));
        // `ssh host cmd </dev/null` sends end of file right behind the command; the pump may have consumed
        // it already, and then nothing more is to be read.
        let limit = if self.early.eof { 0 } else { u64::MAX };
        let rest = tokio::io::AsyncReadExt::take(self.read.make_reader(), limit);
        tokio::io::AsyncReadExt::chain(early, rest)
    }

    /// What goes to the client's standard output.
    pub fn stdout(&self) -> impl AsyncWrite + 'static {
        self.write.make_writer()
    }

    /// Completes when the channel can no longer be used: the client closed the channel or the connection,
    /// or the server is shutting down. A handler that waits for something other than the channel (a
    /// computation) selects on this to stop early.
    pub async fn closed(&self) {
        self.closed.cancelled().await;
    }

    /// The token behind [`closed`](Self::closed), for code that needs it while it borrows the channel
    /// otherwise (for example while reading [`stdin`](Self::stdin)).
    pub fn closed_token(&self) -> CancellationToken {
        self.closed.clone()
    }

    /// What goes to the client's standard error (shown by `ssh` and by git as `remote:` text).
    pub fn stderr(&self) -> impl AsyncWrite + 'static {
        self.write.make_writer_ext(Some(1))
    }
}

/// Runs the commands of authenticated clients. Git over SSH (E06.9) implements it.
pub trait SshExecHandler: Send + Sync + 'static {
    /// Runs the command and returns its exit status (0: success). The server closes the channel after
    /// the return. Return early when a write to the channel fails: the client has gone.
    fn exec<'a>(&'a self, request: ExecRequest, channel: &'a mut ExecChannel) -> BoxFuture<'a, u32>;
}

/// The handler used until git over SSH exists: every command is refused with a message on standard error.
#[derive(Debug, Clone, Copy, Default)]
pub struct RefuseExec;

impl SshExecHandler for RefuseExec {
    fn exec<'a>(&'a self, _request: ExecRequest, channel: &'a mut ExecChannel) -> BoxFuture<'a, u32> {
        Box::pin(async move {
            let mut stderr = channel.stderr();
            let _ = stderr
                .write_all(b"ferabido-cove: running commands over SSH is not supported (yet)\n")
                .await;
            let _ = stderr.flush().await;
            1
        })
    }
}

/// Why the SSH server could not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SshError {
    /// The host keys could not be loaded or created.
    #[error("cannot set up the SSH host keys")]
    HostKeys(#[from] HostKeyError),
    /// The listener could not be bound.
    #[error("cannot listen for SSH on {addr}")]
    Bind {
        /// The configured address.
        addr: SocketAddr,
        /// The cause, for example "address already in use".
        #[source]
        source: std::io::Error,
    },
}

struct Shared {
    config: Arc<Config>,
    authenticator: Arc<dyn SshAuthenticator>,
    exec: Arc<dyn SshExecHandler>,
    limiter: Limiter,
    auth_timeout: Duration,
    shutdown_grace: Duration,
    /// Cancelled when the server shuts down; the connections' and channels' tokens are its children.
    shutdown: CancellationToken,
}

/// A running SSH server. Stop it with [`shutdown`](Self::shutdown); dropping it stops accepting too.
#[derive(Debug)]
pub struct SshServer {
    local_addr: SocketAddr,
    fingerprints: Vec<String>,
    stop: watch::Sender<bool>,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl SshServer {
    /// Loads or creates the host keys, binds the listener and starts accepting connections.
    pub async fn start(
        config: SshConfig,
        authenticator: Arc<dyn SshAuthenticator>,
        exec: Arc<dyn SshExecHandler>,
    ) -> Result<SshServer, SshError> {
        let dir = config.host_key_dir.clone();
        let rsa = config.rsa_host_key;
        // Key generation is CPU work (RSA takes seconds): off the async threads.
        let keys = tokio::task::spawn_blocking(move || HostKeys::load_or_create(&dir, rsa))
            .await
            .map_err(|e| {
                SshError::HostKeys(HostKeyError::Generate {
                    algorithm: "host",
                    reason: e.to_string(),
                })
            })??;
        let listener = TcpListener::bind(config.listen)
            .await
            .map_err(|source| SshError::Bind {
                addr: config.listen,
                source,
            })?;
        let local_addr = listener.local_addr().map_err(|source| SshError::Bind {
            addr: config.listen,
            source,
        })?;
        let fingerprints = keys.fingerprints();
        let shutdown = CancellationToken::new();
        let shared = Arc::new(Shared {
            config: Arc::new(russh_config(&config, keys)),
            authenticator,
            exec,
            limiter: Limiter::new(config.max_connections, config.max_connections_per_address),
            auth_timeout: config.auth_timeout,
            shutdown_grace: config.shutdown_grace,
            shutdown: shutdown.clone(),
        });
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(accept_loop(listener, shared, stopped));
        tracing::info!(addr = %local_addr, host_keys = ?fingerprints, "SSH server started");
        Ok(SshServer {
            local_addr,
            fingerprints,
            stop,
            shutdown,
            task,
        })
    }

    /// The address the server listens on (with the real port when port 0 was configured).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// The `SHA256:...` fingerprints of the host keys.
    pub fn host_key_fingerprints(&self) -> &[String] {
        &self.fingerprints
    }

    /// Stops accepting, gives open connections the configured grace to finish, then cuts them.
    pub async fn shutdown(self) {
        // Running commands are told first, so they stop within the grace period.
        self.shutdown.cancel();
        let _ = self.stop.send(true);
        let _ = self.task.await;
        tracing::info!("SSH server stopped");
    }
}

fn russh_config(config: &SshConfig, keys: HostKeys) -> Config {
    let mut methods = MethodSet::empty();
    methods.push(MethodKind::PublicKey);
    Config {
        methods,
        keys: keys.keys().to_vec(),
        auth_rejection_time: config.auth_rejection_delay,
        auth_rejection_time_initial: Some(Duration::ZERO),
        max_auth_attempts: config.max_auth_attempts.max(1),
        inactivity_timeout: Some(config.idle_timeout),
        preferred: preferred(),
        ..Config::default()
    }
}

/// The algorithms the server offers, in preference order: modern ones only.
fn preferred() -> Preferred {
    Preferred {
        kex: Cow::Owned(vec![
            kex::CURVE25519,
            kex::CURVE25519_PRE_RFC_8731,
            kex::EXTENSION_SUPPORT_AS_SERVER,
            kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
        ]),
        key: Cow::Owned(vec![
            Algorithm::Ed25519,
            Algorithm::Rsa {
                hash: Some(HashAlg::Sha512),
            },
            Algorithm::Rsa {
                hash: Some(HashAlg::Sha256),
            },
        ]),
        cipher: Cow::Owned(vec![
            cipher::CHACHA20_POLY1305,
            cipher::AES_256_GCM,
            cipher::AES_128_GCM,
        ]),
        mac: Cow::Owned(vec![mac::HMAC_SHA512_ETM, mac::HMAC_SHA256_ETM]),
        compression: Cow::Owned(vec![russh::compression::NONE]),
        ..Preferred::DEFAULT
    }
}

async fn accept_loop(listener: TcpListener, shared: Arc<Shared>, mut stopped: watch::Receiver<bool>) {
    let mut connections: JoinSet<()> = JoinSet::new();
    loop {
        tokio::select! {
            _ = stopped.changed() => break,
            // Finished connections are reaped as they go.
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => {
                let (stream, remote) = match accepted {
                    Ok(pair) => pair,
                    Err(error) => {
                        // Out of file descriptors and the like: do not spin.
                        tracing::warn!(%error, "SSH accept failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let permit = match shared.limiter.acquire(remote.ip()) {
                    Ok(permit) => permit,
                    Err(why) => {
                        tracing::warn!(%remote, ?why, "SSH connection refused: limit reached");
                        drop(stream);
                        continue;
                    }
                };
                if let Err(error) = stream.set_nodelay(true) {
                    tracing::debug!(%error, "cannot set TCP_NODELAY");
                }
                let shared = shared.clone();
                let stopped = stopped.clone();
                connections.spawn(async move {
                    serve_connection(stream, remote, shared, stopped).await;
                    drop(permit);
                });
            }
        }
    }
    drop(listener);
    // Open connections: told to go, then cut when the grace is over.
    let grace = shared.shutdown_grace;
    let drained =
        tokio::time::timeout(grace, async { while connections.join_next().await.is_some() {} }).await;
    if drained.is_err() {
        tracing::warn!(
            open = connections.len(),
            "SSH connections still open after the grace period"
        );
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    }
}

async fn serve_connection(
    stream: tokio::net::TcpStream,
    remote: SocketAddr,
    shared: Arc<Shared>,
    mut stopped: watch::Receiver<bool>,
) {
    let authenticated = Arc::new(AtomicBool::new(false));
    let attempted = Arc::new(AtomicBool::new(false));
    let handler = Connection {
        shared: shared.clone(),
        remote,
        authenticated: authenticated.clone(),
        attempted: attempted.clone(),
        login: String::new(),
        identity: None,
        channels: HashMap::new(),
        connection_closed: shared.shutdown.child_token(),
    };
    let started = tokio::time::Instant::now();
    // The protocol banner exchange is part of the time to authenticate: a client that connects and says
    // nothing is cut like one that never authenticates.
    let running = match tokio::time::timeout(
        shared.auth_timeout,
        russh::server::run_stream(shared.config.clone(), stream, handler),
    )
    .await
    {
        Ok(Ok(running)) => running,
        Ok(Err(error)) => {
            tracing::debug!(%remote, %error, "SSH handshake failed");
            return;
        }
        Err(_) => {
            tracing::debug!(%remote, "SSH handshake timed out");
            return;
        }
    };
    let handle = running.handle();
    tokio::pin!(running);
    let deadline = started + shared.auth_timeout;
    let mut auth_pending = true;
    let outcome = loop {
        tokio::select! {
            result = &mut running => break Some(result),
            _ = tokio::time::sleep_until(deadline), if auth_pending => {
                auth_pending = false;
                if !authenticated.load(Ordering::Acquire) {
                    tracing::debug!(%remote, "SSH authentication timed out");
                    let _ = handle
                        .disconnect(Disconnect::ByApplication, "authentication timed out".into(), String::new())
                        .await;
                    break None;
                }
            }
            _ = stopped.changed() => {
                let _ = handle
                    .disconnect(Disconnect::ByApplication, "the server is shutting down".into(), String::new())
                    .await;
                break None;
            }
        }
    };
    match outcome {
        Some(Ok(())) => {}
        Some(Err(error)) => tracing::debug!(%remote, %error, "SSH connection ended with an error"),
        // Disconnect sent: the session ends by itself; do not wait long for a client that is gone.
        None => {
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut running).await;
        }
    }
    shared
        .authenticator
        .connection_ended(
            remote,
            attempted.load(Ordering::Acquire),
            authenticated.load(Ordering::Acquire),
        )
        .await;
}

/// What a channel needs between its opening and its request.
struct Slot {
    write: Option<ChannelWriteHalf<Msg>>,
    /// Asks the pump task for the read half (the answer comes through the inner sender).
    takeover: Option<oneshot::Sender<oneshot::Sender<(ChannelReadHalf, Early)>>>,
    /// Whether a shell or command was requested already.
    started: bool,
    /// Whether the client asked for a pty. None is allocated; the request is accepted so that clients
    /// that insist on a terminal (`ssh -tt`) get the greeting instead of an error.
    pty: bool,
    env_requests: usize,
    git_protocol: Option<String>,
    /// Cancelled when the channel or the connection closes, or the server shuts down.
    closed: CancellationToken,
}

/// The most input kept for a command that is still starting.
const MAX_EARLY_BYTES: usize = 1024 * 1024;

/// Input and end of file the pump consumed before the command took the channel over.
#[derive(Debug, Default)]
struct Early {
    data: Vec<u8>,
    eof: bool,
}

/// Reads and drops what the client sends on a channel until a command takes the channel over: an unread
/// channel would fill its buffer and stall the whole connection.
async fn pump(
    mut read: ChannelReadHalf,
    mut takeover: oneshot::Receiver<oneshot::Sender<(ChannelReadHalf, Early)>>,
) {
    let mut eof = false;
    let mut data = Vec::new();
    loop {
        tokio::select! {
            reply = &mut takeover => {
                if let Ok(reply) = reply {
                    let _ = reply.send((read, Early { data, eof }));
                }
                return;
            }
            message = read.wait() => {
                match message {
                    None => return,
                    Some(ChannelMsg::Eof) => eof = true,
                    // Input that arrives while the command is being started is kept, up to a limit.
                    Some(ChannelMsg::Data { data: chunk }) if data.len() + chunk.len() <= MAX_EARLY_BYTES => {
                        data.extend_from_slice(&chunk);
                    }
                    Some(_) => {}
                }
            }
        }
    }
}

struct Connection {
    shared: Arc<Shared>,
    remote: SocketAddr,
    authenticated: Arc<AtomicBool>,
    /// Set when the client offered or presented a key.
    attempted: Arc<AtomicBool>,
    login: String,
    identity: Option<(SshIdentity, String)>,
    channels: HashMap<ChannelId, Slot>,
    /// Cancelled when the connection ends (this handler is dropped) or the server shuts down.
    connection_closed: CancellationToken,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.connection_closed.cancel();
    }
}

impl Connection {
    fn offer(&self, user: &str, key: &PublicKey, algorithm: &Algorithm) -> Option<KeyOffer> {
        // SHA-1 signatures (`ssh-rsa`) are not accepted; the host key list already leaves them out.
        if matches!(algorithm, Algorithm::Rsa { hash: None }) {
            return None;
        }
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let mut line = key.clone();
        line.set_comment("");
        let public_key = line.to_openssh().ok()?;
        Some(KeyOffer {
            login: user.to_owned(),
            algorithm: algorithm.to_string(),
            fingerprint,
            public_key,
            remote: self.remote,
            verified: false,
        })
    }

    async fn lookup(
        &self,
        user: &str,
        key: &PublicKey,
        algorithm: &Algorithm,
        verified: bool,
    ) -> Option<(KeyOffer, SshIdentity)> {
        self.attempted.store(true, Ordering::Release);
        let mut offer = self.offer(user, key, algorithm)?;
        offer.verified = verified;
        let identity = self.shared.authenticator.authenticate_key(&offer).await?;
        Some((offer, identity))
    }
}

fn is_printable_token(value: &str) -> bool {
    value.bytes().all(|b| b.is_ascii_graphic())
}

impl Handler for Connection {
    type Error = russh::Error;

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        offer: PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(
            match self.lookup(user, offer.public_key, offer.algorithm, false).await {
                Some(_) => Auth::Accept,
                None => Auth::reject(),
            },
        )
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        match self.lookup(user, key.public_key, key.algorithm, true).await {
            Some((offer, identity)) => {
                tracing::debug!(remote = %self.remote, fingerprint = %offer.fingerprint, "SSH key accepted");
                self.login = user.to_owned();
                self.identity = Some((identity, offer.fingerprint));
                Ok(Auth::Accept)
            }
            None => {
                tracing::info!(remote = %self.remote, "SSH key refused");
                Ok(Auth::reject())
            }
        }
    }

    async fn auth_succeeded(&mut self, _session: &mut Session) -> Result<(), Self::Error> {
        self.authenticated.store(true, Ordering::Release);
        Ok(())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.identity.is_none() || self.channels.len() >= MAX_CHANNELS {
            reply.reject(russh::ChannelOpenFailure::ResourceShortage).await;
            return Ok(());
        }
        let id = channel.id();
        let (read, write) = channel.split();
        let (takeover, takeover_rx) = oneshot::channel();
        tokio::spawn(pump(read, takeover_rx));
        self.channels.insert(
            id,
            Slot {
                write: Some(write),
                takeover: Some(takeover),
                started: false,
                pty: false,
                env_requests: 0,
                git_protocol: None,
                closed: self.connection_closed.child_token(),
            },
        );
        reply.accept().await;
        Ok(())
    }

    async fn channel_close(&mut self, channel: ChannelId, _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(slot) = self.channels.remove(&channel) {
            slot.closed.cancel();
        }
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        match self.channels.get_mut(&channel) {
            Some(slot) if !slot.started => {
                slot.pty = true;
                session.channel_success(channel)?;
            }
            _ => session.channel_failure(channel)?,
        }
        Ok(())
    }

    async fn x11_request(
        &mut self,
        channel: ChannelId,
        _single_connection: bool,
        _x11_auth_protocol: &str,
        _x11_auth_cookie: &str,
        _x11_screen_number: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn agent_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<bool, Self::Error> {
        session.channel_failure(channel)?;
        Ok(false)
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn env_request(
        &mut self,
        channel: ChannelId,
        variable_name: &str,
        variable_value: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Some(slot) = self.channels.get_mut(&channel) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        slot.env_requests += 1;
        // Only GIT_PROTOCOL is taken (git sends it for protocol v2); everything else is refused, and so
        // is anything odd about it. A refusal is harmless: git then speaks protocol v0.
        let accepted = slot.env_requests <= MAX_ENV_REQUESTS
            && !slot.started
            && variable_name == "GIT_PROTOCOL"
            && variable_value.len() <= MAX_GIT_PROTOCOL_BYTES
            && is_printable_token(variable_value);
        if accepted {
            slot.git_protocol = Some(variable_value.to_owned());
            session.channel_success(channel)?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        let (Some(slot), Some((identity, _))) = (self.channels.get_mut(&channel), self.identity.as_ref())
        else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        if slot.started {
            session.channel_failure(channel)?;
            return Ok(());
        }
        slot.started = true;
        session.channel_success(channel)?;
        // A terminal in raw mode needs the carriage return.
        let newline = if slot.pty { "\r\n" } else { "\n" };
        let greeting = format!(
            "Hi {}! You've successfully authenticated, but ferabido-cove does not provide shell access.{newline}",
            identity.name
        );
        session.data(channel, greeting.into_bytes())?;
        session.exit_status_request(channel, 0)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let (Some(slot), Some((identity, fingerprint))) =
            (self.channels.get_mut(&channel), self.identity.as_ref())
        else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        let command = match std::str::from_utf8(data) {
            Ok(command) if !slot.started && data.len() <= MAX_COMMAND_BYTES => command.to_owned(),
            _ => {
                session.channel_failure(channel)?;
                return Ok(());
            }
        };
        let closed = slot.closed.clone();
        let (Some(takeover), Some(write)) = (slot.takeover.take(), slot.write.take()) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        slot.started = true;
        session.channel_success(channel)?;
        let request = ExecRequest {
            identity: identity.clone(),
            fingerprint: fingerprint.clone(),
            login: self.login.clone(),
            remote: self.remote,
            command,
            git_protocol: slot.git_protocol.clone(),
        };
        let exec = self.shared.exec.clone();
        tokio::spawn(async move {
            let (reply, read) = oneshot::channel();
            if takeover.send(reply).is_err() {
                return;
            }
            let Ok((read, early)) = read.await else { return };
            let mut channel = ExecChannel {
                read,
                early,
                write,
                closed,
            };
            let status = exec.exec(request, &mut channel).await;
            // Errors here mean the client is gone.
            let _ = channel.write.exit_status(status).await;
            let _ = channel.write.eof().await;
            let _ = channel.write.close().await;
        });
        Ok(())
    }
}
