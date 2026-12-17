//! The built-in SSH server (E06.7): a `russh` server inside the process.
//!
//! What it does today:
//!
//! - **Host keys**: Ed25519 (always) and RSA (optional) in `<data>/ssh`, generated on the first start,
//!   loaded afterwards, mode 0600 ([`hostkeys`]).
//! - **Algorithms**: key exchange `curve25519-sha256`; ciphers `chacha20-poly1305@openssh.com` and
//!   AES-GCM; host keys `ssh-ed25519` and `rsa-sha2-256/512`; MACs only as the `-etm` SHA-2 variants (the
//!   AEAD ciphers need none); no compression; nothing with SHA-1, no Diffie-Hellman groups, no CBC.
//! - **Authentication**: public keys only. The server asks one function, [`SshAuthenticator`], whether a key
//!   is known and who it belongs to (an [`Actor`](cove_core::Actor)); passwords, keyboard-interactive and
//!   `none` are refused. Which user name the client logs in with (`git@host`) does not matter.
//! - **No shell, no pty**: an interactive login gets a greeting and exit status 0; a pty request is
//!   accepted (so `ssh -tt` gets the greeting) but no pty is allocated. Port forwarding, subsystems, X11 and agent forwarding are refused too.
//! - **Commands**: an `exec` request is handed to an [`SshExecHandler`] together with the environment
//!   variable `GIT_PROTOCOL` the client sent for that channel. The default handler refuses with a clear
//!   message; git over SSH (E06.9) plugs `git-upload-pack` and `git-receive-pack` in here.
//! - **Limits**: connections in total and per client address, a time to authenticate, an idle timeout,
//!   a number of authentication attempts per connection, a number of channels per connection.
//!
//! The crate holds no rules: whether a key is valid and whom it belongs to is the key service's decision,
//! reached through [`SshAuthenticator`].

mod git;
pub mod hostkeys;
mod limits;
mod server;

pub use git::{ExecIo, ExecJob, GitOverSsh, KeyService, serve_exec};
pub use hostkeys::{HostKeyError, HostKeys};
pub use server::{
    BoxFuture, ExecChannel, ExecRequest, KeyOffer, RefuseExec, SshAuthenticator, SshConfig, SshError,
    SshExecHandler, SshIdentity, SshServer,
};
