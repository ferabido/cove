//! The SSH client of the server (E18.3): what push mirrors use to reach `ssh://` remotes.
//!
//! It is an in-process `russh` client, so no `ssh` binary is started. It plugs into the library's connector
//! through [`cove_git::SshDialer`]; the transfer itself runs on a blocking thread, so the async stream of the
//! channel is bridged to blocking `Read` and `Write` with the runtime handle.
//!
//! - **Addresses.** The host is resolved here and every address passes the guard (the rules of webhooks:
//!   public addresses only unless `webhooks.allowed_hosts` lists the host); the connection goes to an address
//!   that was checked, so the answer cannot change between check and use.
//! - **Host key.** Trust on first use: at the first connection the fingerprint is recorded
//!   ([`cove_git::SshRequest::seen_host_key`]) and stored by the service; later connections must show the same.
//! - **Keys.** Key pairs are Ed25519, made with the system random number generator; the private key is
//!   returned in OpenSSH format for the service to seal.
//! - **Limits.** Authentication by public key only; connecting, authenticating and starting the command each
//!   have a time limit.

use std::convert::Infallible;
use std::future::Future;
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use cove_git::{SshDialer, SshKeyPair, SshRequest, SshStreams};
use rand_core::{TryCryptoRng, TryRng};
use russh::client::{self, Handler};
use russh::keys::PrivateKeyWithHashAlg;
use russh::keys::ssh_key::{Algorithm, HashAlg, LineEnding, PrivateKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::runtime::Handle;

const STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// Resolves a host and checks every address; the addresses to connect to, or the reason for the refusal.
pub type AddressGuard = Arc<
    dyn Fn(String, u16) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send>>
        + Send
        + Sync,
>;

/// The dialer.
pub struct RusshDialer {
    runtime: Handle,
    guard: AddressGuard,
}

impl RusshDialer {
    /// A dialer that runs its connections on `runtime` and asks `guard` for the addresses.
    pub fn new(runtime: Handle, guard: AddressGuard) -> Self {
        Self { runtime, guard }
    }
}

struct Rng;

impl TryRng for Rng {
    type Error = Infallible;
    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        let mut b = [0u8; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        let mut b = [0u8; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Infallible> {
        getrandom::fill(dst).expect("the system random number generator failed");
        Ok(())
    }
}

impl TryCryptoRng for Rng {}

struct Client {
    expected: Option<String>,
    seen: Arc<std::sync::Mutex<Option<String>>>,
}

impl Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Ok(false);
        };
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        if let Ok(mut seen) = self.seen.lock() {
            *seen = Some(fingerprint.clone());
        }
        Ok(self.expected.as_ref().is_none_or(|e| *e == fingerprint))
    }
}

fn refused(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

fn unreachable(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionRefused, message.into())
}

impl SshDialer for RusshDialer {
    fn generate_key(&self, comment: &str) -> Result<SshKeyPair, String> {
        let mut key = PrivateKey::random(&mut Rng, Algorithm::Ed25519).map_err(|e| e.to_string())?;
        key.set_comment(comment);
        let private = key.to_openssh(LineEnding::LF).map_err(|e| e.to_string())?;
        let public = key.public_key().to_openssh().map_err(|e| e.to_string())?;
        Ok(SshKeyPair {
            private_key: private.to_string(),
            public_key: public,
        })
    }

    fn dial(&self, request: &SshRequest) -> io::Result<SshStreams> {
        let key = PrivateKey::from_openssh(request.private_key.as_bytes())
            .map_err(|_| refused("the key of the mirror cannot be read"))?;
        let port = request.port.unwrap_or(22);
        let user = request.user.clone().unwrap_or_else(|| "git".to_owned());
        let host = request.host.clone();
        let guard = self.guard.clone();
        let (expected, seen, command, git_protocol) = (
            request.expected_host_key.clone(),
            request.seen_host_key.clone(),
            request.command.clone(),
            request.git_protocol.clone(),
        );
        self.runtime.block_on(async move {
            let addrs = guard(host, port).await.map_err(refused)?;
            let config = Arc::new(client::Config {
                inactivity_timeout: Some(Duration::from_secs(300)),
                ..Default::default()
            });
            let handler = Client {
                expected: expected.clone(),
                seen: seen.clone(),
            };
            let mut session =
                tokio::time::timeout(STEP_TIMEOUT, client::connect(config, &addrs[..], handler))
                    .await
                    .map_err(|_| unreachable("the connection timed out"))?
                    .map_err(|e| {
                        if expected.is_some() && seen.lock().ok().is_some_and(|s| s.is_some()) {
                            refused("the host key of the remote changed")
                        } else {
                            unreachable(format!("cannot connect: {e}"))
                        }
                    })?;
            let rsa_hash = session.best_supported_rsa_hash().await.ok().flatten().flatten();
            let auth = tokio::time::timeout(
                STEP_TIMEOUT,
                session.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), rsa_hash)),
            )
            .await
            .map_err(|_| unreachable("the login timed out"))?
            .map_err(|e| unreachable(format!("the login failed: {e}")))?;
            if !auth.success() {
                return Err(refused("the remote refused the key"));
            }
            let channel = session
                .channel_open_session()
                .await
                .map_err(|e| unreachable(format!("cannot open a channel: {e}")))?;
            if let Some(protocol) = git_protocol {
                // A server may refuse the variable; version 0 is used then.
                let _ = channel.set_env(false, "GIT_PROTOCOL", protocol).await;
            }
            channel
                .exec(true, command)
                .await
                .map_err(|e| unreachable(format!("cannot start the command: {e}")))?;
            let (read, write) = tokio::io::split(channel.into_stream());
            let session = Arc::new(session);
            Ok(SshStreams {
                reader: Box::new(BlockingReader {
                    runtime: Handle::current(),
                    inner: read,
                    _session: session.clone(),
                }),
                writer: Box::new(BlockingWriter {
                    runtime: Handle::current(),
                    inner: write,
                    _session: session,
                }),
            })
        })
    }
}

type Stream = russh::ChannelStream<client::Msg>;

struct BlockingReader {
    runtime: Handle,
    inner: ReadHalf<Stream>,
    _session: Arc<client::Handle<Client>>,
}

impl Read for BlockingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.runtime.block_on(self.inner.read(buf))
    }
}

struct BlockingWriter {
    runtime: Handle,
    inner: WriteHalf<Stream>,
    _session: Arc<client::Handle<Client>>,
}

impl Write for BlockingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.runtime.block_on(self.inner.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.runtime.block_on(self.inner.flush())
    }
}

impl Drop for BlockingWriter {
    fn drop(&mut self) {
        // Tell the remote command that its input ends.
        let _ = self.runtime.block_on(self.inner.shutdown());
    }
}
