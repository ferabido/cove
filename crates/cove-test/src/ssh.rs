//! SSH in tests: the OpenSSH client with an isolated configuration, a key lookup for the server that
//! knows the keys a test allows, and a command handler that echoes what the server passes it.
//!
//! The client is `/usr/bin/ssh` (or the first `ssh` on `PATH`); the keys come from `ssh-keygen`. Nothing
//! reads the machine's `~/.ssh`, agent or known hosts: `-F /dev/null`, a known-hosts file and `HOME` in the
//! temporary directory, `IdentitiesOnly`, no agent.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use cove_core::Actor;
use cove_transport::ssh::{
    BoxFuture, ExecChannel, ExecRequest, KeyOffer, SshAuthenticator, SshExecHandler, SshIdentity,
};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;

/// A key lookup for the SSH server that knows the keys a test allows (by fingerprint).
#[derive(Debug, Default)]
pub struct StaticKeys {
    allowed: Mutex<HashMap<String, SshIdentity>>,
    offers: Mutex<Vec<KeyOffer>>,
}

impl StaticKeys {
    /// An empty lookup: every key is refused until [`allow`](Self::allow) is called.
    pub fn new() -> Arc<StaticKeys> {
        Arc::default()
    }

    /// Lets the key with this fingerprint (`SHA256:...`) in as the user `name`, acting as `actor`.
    pub fn allow(&self, fingerprint: &str, name: &str, actor: Actor) {
        self.allowed.lock().unwrap().insert(
            fingerprint.to_owned(),
            SshIdentity {
                actor,
                name: name.to_owned(),
            },
        );
    }

    /// Lets a key of [`SshClient::keygen`] in as the user `name` (acting as `Actor::System`).
    pub fn allow_key(&self, key: &ClientKey, name: &str) {
        self.allow(&key.fingerprint, name, Actor::System);
    }

    /// Every key offer the server asked about, in order.
    pub fn offers(&self) -> Vec<KeyOffer> {
        self.offers.lock().unwrap().clone()
    }
}

impl SshAuthenticator for StaticKeys {
    fn authenticate_key<'a>(&'a self, offer: &'a KeyOffer) -> BoxFuture<'a, Option<SshIdentity>> {
        self.offers.lock().unwrap().push(offer.clone());
        let found = self.allowed.lock().unwrap().get(&offer.fingerprint).cloned();
        Box::pin(async move { found })
    }
}

/// A command handler that answers every command with what the server passed it, one `key=value` line per
/// field (`command`, `git_protocol`, `user`, `fingerprint`), and exit status 0.
#[derive(Debug, Default, Clone, Copy)]
pub struct EchoExec;

impl SshExecHandler for EchoExec {
    fn exec<'a>(&'a self, request: ExecRequest, channel: &'a mut ExecChannel) -> BoxFuture<'a, u32> {
        Box::pin(async move {
            let text = format!(
                "command={}\ngit_protocol={}\nuser={}\nfingerprint={}\n",
                request.command,
                request.git_protocol.as_deref().unwrap_or("-"),
                request.identity.name,
                request.fingerprint,
            );
            let mut out = channel.stdout();
            let _ = out.write_all(text.as_bytes()).await;
            let _ = out.flush().await;
            0
        })
    }
}

/// A key pair made by `ssh-keygen`.
#[derive(Debug, Clone)]
pub struct ClientKey {
    /// The private key file.
    pub private: PathBuf,
    /// The public key line (`ssh-ed25519 AAAA... comment`).
    pub public: String,
    /// `SHA256:...`, as the server computes it.
    pub fingerprint: String,
}

/// What an `ssh` run printed.
#[derive(Debug, Clone)]
pub struct SshOutput {
    /// The exit status (255 when `ssh` itself failed, -1 when killed by a signal).
    pub status: i32,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
}

/// The OpenSSH client with its own temporary home, known-hosts file and keys.
#[derive(Debug)]
pub struct SshClient {
    dir: TempDir,
    ssh: PathBuf,
    keygen: PathBuf,
}

impl SshClient {
    /// Finds `ssh` and `ssh-keygen`; `None` when they are not installed.
    pub fn find() -> Option<SshClient> {
        Some(SshClient {
            dir: tempfile::Builder::new()
                .prefix("cove-ssh-client-")
                .tempdir()
                .ok()?,
            ssh: which("ssh")?,
            keygen: which("ssh-keygen")?,
        })
    }

    /// Like [`find`](Self::find), panicking when OpenSSH is missing.
    #[track_caller]
    pub fn new() -> SshClient {
        SshClient::find().expect("the OpenSSH client (ssh, ssh-keygen) is not installed")
    }

    /// The temporary home of the client.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The known-hosts file the client writes accepted host keys to.
    pub fn known_hosts(&self) -> PathBuf {
        self.dir.path().join("known_hosts")
    }

    /// Makes a key pair (`kind` is an `ssh-keygen -t` type: `ed25519`, `rsa`, `ecdsa`).
    #[track_caller]
    pub fn keygen(&self, name: &str, kind: &str) -> ClientKey {
        self.keygen_bits(name, kind, None)
    }

    /// Like [`keygen`](Self::keygen) with a key size (`-b`): 256, 384 or 521 for `ecdsa`, 3072 for `rsa`.
    #[track_caller]
    pub fn keygen_bits(&self, name: &str, kind: &str, bits: Option<u32>) -> ClientKey {
        let private = self.dir.path().join(format!("id_{name}"));
        let mut generate = Command::new(&self.keygen);
        generate.args(["-q", "-t", kind, "-N", "", "-C", name]);
        if let Some(bits) = bits {
            generate.arg("-b").arg(bits.to_string());
        }
        let output = generate
            .arg("-f")
            .arg(&private)
            .output_registered()
            .expect("run ssh-keygen");
        assert!(
            output.status.success(),
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let public = std::fs::read_to_string(private.with_extension("pub"))
            .or_else(|_| std::fs::read_to_string(format!("{}.pub", private.display())))
            .expect("read the public key")
            .trim()
            .to_owned();
        let listing = Command::new(&self.keygen)
            .args(["-l", "-E", "sha256", "-f"])
            .arg(&private)
            .output_registered()
            .expect("run ssh-keygen -l");
        let text = String::from_utf8_lossy(&listing.stdout).into_owned();
        let fingerprint = text
            .split_whitespace()
            .nth(1)
            .unwrap_or_else(|| panic!("no fingerprint in {text:?}"))
            .to_owned();
        ClientKey {
            private,
            public,
            fingerprint,
        }
    }

    /// Starts `ssh` with `command` and a standard input that stays open (a client that sends nothing and
    /// does not close), registered as a harness child. The caller ends it with `kill` and `wait`.
    pub fn spawn_held(&self, addr: SocketAddr, key: &ClientKey, command: &[&str]) -> std::process::Child {
        let mut cmd = Command::new(&self.ssh);
        cmd.env_clear()
            .env("HOME", self.dir.path())
            .args(["-F", "/dev/null", "-T"])
            .arg("-o")
            .arg(format!("UserKnownHostsFile={}", self.known_hosts().display()))
            .args([
                "-o",
                "GlobalKnownHostsFile=/dev/null",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "IdentityAgent=none",
                "-o",
                "LogLevel=ERROR",
            ])
            .arg("-i")
            .arg(&key.private)
            .args(["-p", &addr.port().to_string(), "-l", "git"])
            .arg(addr.ip().to_string())
            .args(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::processes::spawn(&mut cmd).expect("run ssh")
    }

    /// The value of `GIT_SSH_COMMAND` that makes the `git` or `ferabido` client use this isolated OpenSSH with
    /// `key` (the port comes from the `ssh://` URL). Nothing of the machine's `~/.ssh` or agent is read.
    pub fn git_ssh_command(&self, key: &ClientKey) -> String {
        format!(
            "{} -F /dev/null -o UserKnownHostsFile={} -o GlobalKnownHostsFile=/dev/null \
             -o StrictHostKeyChecking=accept-new -o IdentitiesOnly=yes -o IdentityAgent=none \
             -o BatchMode=yes -o ConnectTimeout=20 -o LogLevel=ERROR -i {}",
            self.ssh.display(),
            self.known_hosts().display(),
            key.private.display()
        )
    }

    /// Runs `ssh` against `addr` as the login `git`, with `key` when given and `options` (each a `-o`
    /// value or other argument, passed as is, and winning over the defaults) before the host, then `command` (empty: an interactive
    /// login). Waits at most 60 seconds.
    pub async fn run(
        &self,
        addr: SocketAddr,
        key: Option<&ClientKey>,
        options: &[&str],
        command: &[&str],
    ) -> SshOutput {
        self.run_env(addr, key, options, command, &[]).await
    }

    /// Like [`run`](Self::run) with environment variables for the `ssh` process (`SendEnv` options pass them
    /// on).
    pub async fn run_env(
        &self,
        addr: SocketAddr,
        key: Option<&ClientKey>,
        options: &[&str],
        command: &[&str],
        env: &[(&str, &str)],
    ) -> SshOutput {
        let mut cmd = Command::new(&self.ssh);
        // OpenSSH takes the first value of an option: the caller's come first so they win over the defaults.
        cmd.env_clear()
            .env("HOME", self.dir.path())
            .args(["-F", "/dev/null", "-T"])
            .args(options)
            .arg("-o")
            .arg(format!("UserKnownHostsFile={}", self.known_hosts().display()))
            .args([
                "-o",
                "GlobalKnownHostsFile=/dev/null",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "IdentityAgent=none",
                "-o",
                "ConnectTimeout=20",
                "-o",
                "LogLevel=ERROR",
            ]);
        if let Some(key) = key {
            cmd.arg("-i").arg(&key.private);
        }
        cmd.args(["-p", &addr.port().to_string(), "-l", "git"])
            .arg(addr.ip().to_string())
            .args(command)
            .stdin(Stdio::null());
        for (name, value) in env {
            cmd.env(name, value);
        }
        let output = tokio::task::spawn_blocking(move || run_registered(&mut cmd))
            .await
            .expect("join")
            .expect("run ssh");
        SshOutput {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

impl Default for SshClient {
    fn default() -> Self {
        SshClient::new()
    }
}

/// Runs a command to its end as a child the harness started (the server must have started none).
fn run_registered(command: &mut Command) -> std::io::Result<std::process::Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = crate::processes::spawn(command)?;
    let pid = child.id();
    let output = child.wait_with_output();
    crate::processes::forget(pid);
    output
}

trait OutputRegistered {
    fn output_registered(&mut self) -> std::io::Result<std::process::Output>;
}

impl OutputRegistered for Command {
    fn output_registered(&mut self) -> std::io::Result<std::process::Output> {
        self.stdin(Stdio::null());
        run_registered(self)
    }
}

fn which(program: &str) -> Option<PathBuf> {
    for dir in ["/usr/bin", "/bin", "/usr/local/bin"] {
        let path = Path::new(dir).join(program);
        if path.is_file() {
            return Some(path);
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}
