//! The built-in SSH server (E06.7) against the OpenSSH client: handshake, greeting, refused password and
//! unknown key, refused commands, `GIT_PROTOCOL`, algorithms, host keys across restarts, limits.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use cove_test::{EchoExec, SshClient, StaticKeys, TestServer};
use cove_transport::ssh::{RefuseExec, SshConfig, SshServer};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

const GREETING: &str =
    "Hi alice! You've successfully authenticated, but rgit-cove does not provide shell access.";

struct Fixture {
    server: TestServer,
    client: SshClient,
    keys: Arc<StaticKeys>,
}

async fn fixture(exec: Option<Arc<dyn cove_transport::ssh::SshExecHandler>>) -> Fixture {
    let keys = StaticKeys::new();
    let mut builder = TestServer::builder().ssh_authenticator(keys.clone());
    if let Some(exec) = exec {
        builder = builder.ssh_exec(exec);
    }
    // Refused attempts are answered after the fixed delay; keep the tests quick.
    let server = builder.start().await;
    Fixture {
        server,
        client: SshClient::new(),
        keys,
    }
}

fn assert_denied(out: &cove_test::SshOutput) {
    assert_eq!(out.status, 255, "{out:?}");
    assert!(out.stderr.contains("Permission denied"), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_accepted_key_gets_the_greeting_for_an_interactive_login() {
    let f = fixture(None).await;
    let key = f.client.keygen("alice", "ed25519");
    f.keys.allow_key(&key, "alice");
    let addr = f.server.ssh_addr();

    // No command, no pty requested.
    let out = f.client.run(addr, Some(&key), &[], &[]).await;
    assert_eq!(out.status, 0, "{out:?}");
    assert_eq!(out.stdout.trim_end(), GREETING, "{out:?}");

    // A pty is requested (and refused: there is none); the greeting comes all the same.
    let out = f.client.run(addr, Some(&key), &["-tt"], &[]).await;
    assert_eq!(out.status, 0, "{out:?}");
    assert!(out.stdout.contains(GREETING), "{out:?}");

    // The server was asked about the key with its fingerprint, the OpenSSH line and the login name.
    let offer = f.keys.offers().pop().unwrap();
    assert_eq!(offer.fingerprint, key.fingerprint);
    assert_eq!(offer.algorithm, "ssh-ed25519");
    assert_eq!(offer.login, "git");
    assert!(
        key.public.starts_with(&offer.public_key),
        "{} vs {}",
        key.public,
        offer.public_key
    );
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_rsa_client_key_works_and_an_unknown_key_is_refused() {
    let f = fixture(None).await;
    let rsa = f.client.keygen("rsa", "rsa");
    let stranger = f.client.keygen("stranger", "ed25519");
    f.keys.allow_key(&rsa, "alice");
    let addr = f.server.ssh_addr();

    let out = f.client.run(addr, Some(&rsa), &[], &[]).await;
    assert_eq!(out.status, 0, "{out:?}");
    assert!(out.stdout.contains(GREETING), "{out:?}");
    // The signature was rsa-sha2-*, never the SHA-1 `ssh-rsa`.
    assert!(
        f.keys
            .offers()
            .iter()
            .all(|o| o.algorithm.starts_with("rsa-sha2-")),
        "{:?}",
        f.keys.offers()
    );

    let out = f
        .client
        .run(addr, Some(&stranger), &["-o", "BatchMode=yes"], &[])
        .await;
    assert_denied(&out);
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn password_and_keyboard_interactive_logins_are_refused() {
    let f = fixture(None).await;
    let addr = f.server.ssh_addr();
    let out = f
        .client
        .run(
            addr,
            None,
            &[
                "-o",
                "PreferredAuthentications=password,keyboard-interactive",
                "-o",
                "PubkeyAuthentication=no",
                "-o",
                "BatchMode=yes",
            ],
            &[],
        )
        .await;
    assert_denied(&out);
    // Only public keys are on offer.
    assert!(out.stderr.contains("(publickey)"), "{out:?}");
    assert!(!out.stderr.contains("password"), "{out:?}");
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_are_refused_with_a_message_by_default() {
    let f = fixture(None).await;
    let key = f.client.keygen("alice", "ed25519");
    f.keys.allow_key(&key, "alice");
    let out = f
        .client
        .run(
            f.server.ssh_addr(),
            Some(&key),
            &[],
            &["git-upload-pack", "'/alice/repo.git'"],
        )
        .await;
    assert_eq!(out.status, 1, "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        out.stderr.contains("running commands over SSH is not supported"),
        "{out:?}"
    );
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_reaches_the_handler_with_the_git_protocol_of_its_channel() {
    let f = fixture(Some(Arc::new(EchoExec))).await;
    let key = f.client.keygen("alice", "ed25519");
    f.keys.allow_key(&key, "alice");
    let addr = f.server.ssh_addr();

    let out = f
        .client
        .run_env(
            addr,
            Some(&key),
            &["-o", "SendEnv=GIT_PROTOCOL"],
            &["git-upload-pack", "'/alice/repo.git'"],
            &[("GIT_PROTOCOL", "version=2")],
        )
        .await;
    assert_eq!(out.status, 0, "{out:?}");
    assert!(
        out.stdout.contains("command=git-upload-pack '/alice/repo.git'\n"),
        "{out:?}"
    );
    assert!(out.stdout.contains("git_protocol=version=2\n"), "{out:?}");
    assert!(out.stdout.contains("user=alice\n"), "{out:?}");
    assert!(
        out.stdout.contains(&format!("fingerprint={}\n", key.fingerprint)),
        "{out:?}"
    );

    // Without the variable none is passed; other variables are never taken.
    let out = f
        .client
        .run_env(
            addr,
            Some(&key),
            &["-o", "SendEnv=EVIL"],
            &["git-receive-pack", "x"],
            &[("EVIL", "1")],
        )
        .await;
    assert_eq!(out.status, 0, "{out:?}");
    assert!(out.stdout.contains("git_protocol=-\n"), "{out:?}");
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_modern_algorithms_are_offered() {
    let f = fixture(None).await;
    let key = f.client.keygen("alice", "ed25519");
    f.keys.allow_key(&key, "alice");
    let addr = f.server.ssh_addr();
    for (option, what) in [
        ("KexAlgorithms=diffie-hellman-group14-sha1", "sha1 kex"),
        ("KexAlgorithms=diffie-hellman-group14-sha256", "dh kex"),
        ("Ciphers=aes128-ctr", "ctr cipher"),
        ("Ciphers=aes128-cbc", "cbc cipher"),
        ("HostKeyAlgorithms=ssh-rsa", "sha1 host key"),
        ("HostKeyAlgorithms=ecdsa-sha2-nistp256", "ecdsa host key"),
    ] {
        let out = f.client.run(addr, Some(&key), &["-o", option], &[]).await;
        // The server ends the connection when nothing matches (the client says why only when verbose).
        assert_eq!(out.status, 255, "{what}: {out:?}");
        assert!(out.stdout.is_empty(), "{what}: {out:?}");
    }
    for option in [
        "Ciphers=chacha20-poly1305@openssh.com",
        "Ciphers=aes256-gcm@openssh.com",
        "KexAlgorithms=curve25519-sha256",
        "HostKeyAlgorithms=ssh-ed25519",
    ] {
        let out = f.client.run(addr, Some(&key), &["-o", option], &[]).await;
        assert_eq!(out.status, 0, "{option}: {out:?}");
    }
    f.server.shutdown().await;
}

fn config(dir: &std::path::Path) -> SshConfig {
    let mut config = SshConfig::new("127.0.0.1:0".parse().unwrap(), dir.join("ssh"));
    config.auth_rejection_delay = Duration::from_millis(50);
    config.shutdown_grace = Duration::from_secs(2);
    config
}

async fn start(config: SshConfig, keys: &Arc<StaticKeys>) -> SshServer {
    SshServer::start(config, keys.clone(), Arc::new(RefuseExec))
        .await
        .unwrap()
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[tokio::test(flavor = "multi_thread")]
async fn the_host_key_is_generated_once_and_survives_restarts() {
    let tmp = tempfile::tempdir().unwrap();
    let client = SshClient::new();
    let keys = StaticKeys::new();
    let key = client.keygen("alice", "ed25519");
    keys.allow_key(&key, "alice");

    let first = start(config(tmp.path()), &keys).await;
    let fingerprints = first.host_key_fingerprints().to_vec();
    assert_eq!(fingerprints.len(), 1);
    let addr = first.local_addr();
    // Strict from the second connection on: the key of the first is remembered in known_hosts.
    let out = client
        .run(addr, Some(&key), &["-o", "HostKeyAlias=cove-test"], &[])
        .await;
    assert_eq!(out.status, 0, "{out:?}");
    first.shutdown().await;

    let key_file = tmp.path().join("ssh/ssh_host_ed25519_key");
    #[cfg(unix)]
    {
        assert_eq!(mode(&key_file), 0o600);
        assert_eq!(mode(&tmp.path().join("ssh")), 0o700);
    }
    let bytes = std::fs::read(&key_file).unwrap();
    assert!(!tmp.path().join("ssh/ssh_host_rsa_key").exists());

    let second = start(config(tmp.path()), &keys).await;
    assert_eq!(second.host_key_fingerprints(), fingerprints);
    assert_eq!(
        std::fs::read(&key_file).unwrap(),
        bytes,
        "the key file is not rewritten"
    );
    let out = client
        .run(
            second.local_addr(),
            Some(&key),
            &["-o", "StrictHostKeyChecking=yes", "-o", "HostKeyAlias=cove-test"],
            &[],
        )
        .await;
    assert_eq!(out.status, 0, "{out:?}");
    second.shutdown().await;

    // A different data directory has a different key, and a changed key is noticed by the client.
    let other_dir = tempfile::tempdir().unwrap();
    let third = start(config(other_dir.path()), &keys).await;
    assert_ne!(third.host_key_fingerprints(), fingerprints);
    let out = client
        .run(
            third.local_addr(),
            Some(&key),
            &["-o", "StrictHostKeyChecking=yes", "-o", "HostKeyAlias=cove-test"],
            &[],
        )
        .await;
    assert_eq!(out.status, 255, "{out:?}");
    third.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_host_key_readable_by_others_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let keys = StaticKeys::new();
    start(config(tmp.path()), &keys).await.shutdown().await;
    let key_file = tmp.path().join("ssh/ssh_host_ed25519_key");
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = SshServer::start(config(tmp.path()), keys.clone(), Arc::new(RefuseExec))
        .await
        .unwrap_err();
    let text = format!("{err}: {}", std::error::Error::source(&err).unwrap());
    assert!(text.contains("accessible by group or others"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_rsa_host_key_is_optional_and_used_when_asked_for() {
    let tmp = tempfile::tempdir().unwrap();
    let client = SshClient::new();
    let keys = StaticKeys::new();
    let key = client.keygen("alice", "ed25519");
    keys.allow_key(&key, "alice");
    let mut cfg = config(tmp.path());
    cfg.rsa_host_key = true;
    let server = start(cfg, &keys).await;
    assert_eq!(server.host_key_fingerprints().len(), 2);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("ssh/ssh_host_rsa_key"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
        "-----BEGIN OPENSSH PRIVATE KEY-----"
    );
    #[cfg(unix)]
    assert_eq!(mode(&tmp.path().join("ssh/ssh_host_rsa_key")), 0o600);
    for algorithm in ["rsa-sha2-512", "rsa-sha2-256", "ssh-ed25519"] {
        let out = client
            .run(
                server.local_addr(),
                Some(&key),
                &[
                    "-o",
                    &format!("HostKeyAlgorithms={algorithm}"),
                    "-o",
                    "UserKnownHostsFile=/dev/null",
                ],
                &[],
            )
            .await;
        assert_eq!(out.status, 0, "{algorithm}: {out:?}");
    }
    server.shutdown().await;
}

/// Reads what the server sends on a new connection until it closes or `wait` passes.
async fn banner(addr: SocketAddr, wait: Duration) -> (TcpStream, Option<String>) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut buf = [0u8; 64];
    let text = match tokio::time::timeout(wait, stream.read(&mut buf)).await {
        Ok(Ok(0)) | Ok(Err(_)) => None,
        Ok(Ok(n)) => Some(String::from_utf8_lossy(&buf[..n]).into_owned()),
        Err(_) => Some(String::new()),
    };
    (stream, text)
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_limits_apply_per_address_and_in_total() {
    let tmp = tempfile::tempdir().unwrap();
    let keys = StaticKeys::new();
    let mut cfg = config(tmp.path());
    cfg.max_connections_per_address = 2;
    cfg.max_connections = 100;
    let server = start(cfg, &keys).await;
    let addr = server.local_addr();

    let (a, first) = banner(addr, Duration::from_secs(5)).await;
    let (b, second) = banner(addr, Duration::from_secs(5)).await;
    assert!(
        first.as_deref().is_some_and(|t| t.starts_with("SSH-2.0-")),
        "{first:?}"
    );
    assert!(
        second.as_deref().is_some_and(|t| t.starts_with("SSH-2.0-")),
        "{second:?}"
    );
    // The third from the same address is closed without a word.
    let (c, third) = banner(addr, Duration::from_secs(5)).await;
    assert_eq!(third, None);
    drop(c);
    // A slot frees when a connection closes.
    drop(a);
    let mut again = None;
    for _ in 0..50 {
        let (d, text) = banner(addr, Duration::from_secs(5)).await;
        if text.is_some() {
            again = Some((d, text));
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(again.is_some(), "the slot of the closed connection was not freed");
    drop(b);
    drop(again);
    server.shutdown().await;

    // The total limit.
    let mut cfg = config(tmp.path());
    cfg.max_connections = 1;
    let server = start(cfg, &keys).await;
    let (_held, first) = banner(server.local_addr(), Duration::from_secs(5)).await;
    assert!(first.is_some());
    let (_, second) = banner(server.local_addr(), Duration::from_secs(5)).await;
    assert_eq!(second, None);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_does_not_authenticate_in_time_is_cut() {
    let tmp = tempfile::tempdir().unwrap();
    let keys = StaticKeys::new();
    let mut cfg = config(tmp.path());
    cfg.auth_timeout = Duration::from_secs(1);
    let server = start(cfg, &keys).await;

    // Silent: no banner of its own.
    let mut silent = TcpStream::connect(server.local_addr()).await.unwrap();
    let mut buf = Vec::new();
    let started = std::time::Instant::now();
    let read = tokio::time::timeout(Duration::from_secs(10), async {
        // The server's banner, then the end of the stream.
        silent.read_to_end(&mut buf).await
    })
    .await;
    assert!(read.is_ok(), "the connection was not closed");
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn too_many_authentication_attempts_end_the_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let client = SshClient::new();
    let keys = StaticKeys::new();
    let mut cfg = config(tmp.path());
    cfg.max_auth_attempts = 2;
    let server = start(cfg, &keys).await;
    let ids: Vec<_> = (0..4)
        .map(|i| client.keygen(&format!("k{i}"), "ed25519"))
        .collect();
    let mut args: Vec<String> = Vec::new();
    for id in &ids {
        args.push("-i".into());
        args.push(id.private.display().to_string());
    }
    let args_ref: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = client.run(server.local_addr(), None, &args_ref, &[]).await;
    assert_eq!(out.status, 255, "{out:?}");
    assert!(out.stderr.contains("Too many authentication attempts"), "{out:?}");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_closes_open_connections() {
    let tmp = tempfile::tempdir().unwrap();
    let keys = StaticKeys::new();
    let server = start(config(tmp.path()), &keys).await;
    let (mut held, banner_text) = banner(server.local_addr(), Duration::from_secs(5)).await;
    assert!(banner_text.is_some());
    tokio::time::timeout(Duration::from_secs(10), server.shutdown())
        .await
        .expect("the shutdown finishes within the grace period");
    let mut rest = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(5), held.read_to_end(&mut rest)).await;
    assert!(closed.is_ok(), "the open connection was not closed");
}
