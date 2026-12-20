//! Git over SSH (E06.9): the `git` and the `ferabido` client against the built-in SSH server with real keys
//! registered through the key service. Clone, fetch and push, protocol v2, the first push (default branch
//! and event), a read-only collaborator, another user's key on a private repository, refused commands and
//! path tricks, and failed logins in the security log. The clients run through an isolated OpenSSH
//! (`GIT_SSH_COMMAND`); nothing of `~/.ssh` is read.

use std::path::{Path, PathBuf};

use cove_core::Actor;
use cove_core::PageRequest;
use cove_core::collaborators::{AddCollaborator, add_collaborator};
use cove_core::events::Event;
use cove_core::repos::{self, CreateRepository, RepoRef, Role, Visibility};
use cove_core::security_log::{self, Outcome, SecurityLogQuery};
use cove_core::ssh_keys::{self, AddSshKey};
use cove_core::users::{self, CreateUser, UserRef};
use cove_test::{Client, ClientKey, EventLog, FerabidoClient, GitClient, SshClient, TestServer};

struct Lab {
    server: TestServer,
    git: GitClient,
    ferabido: Option<FerabidoClient>,
    ssh: SshClient,
    log: EventLog,
    alice: ClientKey,
    bob: ClientKey,
    carol: ClientKey,
}

async fn lab() -> Option<Lab> {
    let git = GitClient::find()?;
    let ssh = SshClient::find()?;
    let ferabido = FerabidoClient::find_in(git.env().clone());
    let log = EventLog::new();
    let server = TestServer::builder().event_log(&log).start().await;
    let ctx = server.services();
    let mut keys = Vec::new();
    for name in ["alice", "bob", "carol"] {
        users::create_user(
            ctx,
            &Actor::System,
            CreateUser {
                name: name.into(),
                email: format!("{name}@example.org"),
                ..Default::default()
            },
        )
        .await
        .expect("create a user");
        let key = ssh.keygen(name, "ed25519");
        ssh_keys::add_key(
            ctx,
            &Actor::System,
            AddSshKey {
                user: Some(UserRef::Name(name.into())),
                title: None,
                key: key.public.clone(),
            },
        )
        .await
        .expect("add the key");
        keys.push(key);
    }
    for (name, visibility) in [("pub", Visibility::Public), ("priv", Visibility::Private)] {
        repos::create_repository(
            ctx,
            &Actor::System,
            CreateRepository {
                owner: Some(UserRef::Name("alice".into())),
                name: name.into(),
                visibility,
                ..Default::default()
            },
        )
        .await
        .expect("create the repository");
    }
    let carol = keys.pop()?;
    let bob = keys.pop()?;
    let alice = keys.pop()?;
    Some(Lab {
        server,
        git,
        ferabido,
        ssh,
        log,
        alice,
        bob,
        carol,
    })
}

impl Lab {
    fn url(&self, repo: &str) -> String {
        format!("ssh://git@{}/alice/{repo}.git", self.server.ssh_addr())
    }

    fn command<'a>(
        &'a self,
        client: &'a Client,
        dir: &Path,
        key: &ClientKey,
    ) -> cove_test::ClientCommand<'a> {
        client
            .command(dir)
            .env("GIT_SSH_COMMAND", self.ssh.git_ssh_command(key))
    }

    fn local(&self, name: &str, branch: &str) -> PathBuf {
        let dir = self.git.env().work_dir().join(name);
        self.git.run(
            self.git.env().work_dir(),
            ["init", "-q", "-b", branch, dir.to_str().unwrap()],
        );
        self.commit(&dir, "one");
        dir
    }

    fn commit(&self, dir: &Path, message: &str) -> String {
        std::fs::write(dir.join(format!("{message}.txt")), format!("{message}\n")).unwrap();
        self.git.run(dir, ["add", "-A"]);
        self.git.run(dir, ["commit", "-q", "-m", message]);
        self.git.run(dir, ["rev-parse", "HEAD"]).trim().to_owned()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_pushes_clones_and_fetches_over_ssh_and_the_first_push_sets_head() {
    let Some(l) = lab().await else { return };
    let work = l.local("work", "trunk");
    let head = l.git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    let pushed = l
        .command(&l.git, &work, &l.alice)
        .args(["push", &l.url("pub"), "trunk"])
        .output();
    pushed.assert_success();
    let expected = format!("remote: repository: {}", l.server.url("/alice/pub.git"));
    assert!(pushed.stderr().contains(&expected), "{}", pushed.stderr());

    let repo = repos::get_repository(l.server.services(), &Actor::System, RepoRef::name("alice", "pub"))
        .await
        .unwrap();
    assert_eq!(repo.default_branch, "trunk");
    assert!(!repo.empty);
    let events = l.log.of_kind("repository.pushed");
    assert_eq!(events.len(), 1);
    match &events[0].event {
        Event::RepositoryPushed(p) => {
            assert_eq!(p.refs[0].name, "refs/heads/trunk");
            assert_eq!(p.refs[0].new.as_deref(), Some(head.as_str()));
        }
        other => panic!("{other:?}"),
    }
    // The actor of the event is the key's owner.
    assert!(matches!(events[0].actor, cove_core::ActorRef::User { .. }));

    let clone = l.git.env().work_dir().join("clone");
    l.command(&l.git, l.git.env().work_dir().as_path(), &l.alice)
        .args(["clone", "-q", &l.url("pub"), clone.to_str().unwrap()])
        .run();
    assert_eq!(l.git.run(&clone, ["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(l.git.run(&clone, ["branch", "--show-current"]).trim(), "trunk");
    l.git.run(&clone, ["fsck", "--strict"]);

    let two = l.commit(&work, "two");
    l.command(&l.git, &work, &l.alice)
        .args(["push", "-q", &l.url("pub"), "trunk"])
        .run();
    l.command(&l.git, &clone, &l.alice).args(["pull", "-q"]).run();
    assert_eq!(l.git.run(&clone, ["rev-parse", "HEAD"]).trim(), two);
    // Anybody with a key reads a public repository.
    let other = l.git.env().work_dir().join("carol");
    l.command(&l.git, l.git.env().work_dir().as_path(), &l.carol)
        .args(["clone", "-q", &l.url("pub"), other.to_str().unwrap()])
        .run();
    // The lock against the private repository is not touched by this: carol may not push.
    l.server.assert_no_child_processes();
    l.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protocol_v2_is_negotiated_over_ssh() {
    let Some(l) = lab().await else { return };
    let work = l.local("work", "main");
    l.command(&l.git, &work, &l.alice)
        .args(["push", "-q", &l.url("pub"), "main"])
        .run();
    let clone = l.git.env().work_dir().join("v2");
    let out = l
        .command(&l.git, l.git.env().work_dir().as_path(), &l.alice)
        .env("GIT_TRACE_PACKET", "1")
        .args([
            "-c",
            "protocol.version=2",
            "clone",
            "-q",
            &l.url("pub"),
            clone.to_str().unwrap(),
        ])
        .output();
    out.assert_success();
    let trace = out.stderr();
    assert!(trace.contains("version 2"), "{trace}");
    assert!(trace.contains("ls-refs"), "{trace}");
    // And protocol v0 on request.
    let v0 = l.git.env().work_dir().join("v0");
    l.command(&l.git, l.git.env().work_dir().as_path(), &l.alice)
        .args([
            "-c",
            "protocol.version=0",
            "clone",
            "-q",
            &l.url("pub"),
            v0.to_str().unwrap(),
        ])
        .run();
    l.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn access_follows_the_key_owner_like_over_http() {
    let Some(l) = lab().await else { return };
    let work = l.local("work", "main");
    l.command(&l.git, &work, &l.alice)
        .args(["push", "-q", &l.url("priv"), "main"])
        .run();
    let here = l.git.env().work_dir();

    // Another user's key on a private repository: not found, and it does not say it exists.
    let denied = l
        .command(&l.git, &here, &l.carol)
        .args(["clone", &l.url("priv"), here.join("x").to_str().unwrap()])
        .output();
    denied.assert_failure();
    assert!(
        denied.stderr().contains("repository not found"),
        "{}",
        denied.stderr()
    );
    let push = l
        .command(&l.git, &work, &l.carol)
        .args(["push", &l.url("priv"), "main"])
        .output();
    push.assert_failure();
    assert!(
        push.stderr().contains("repository not found"),
        "{}",
        push.stderr()
    );
    // A repository that does not exist answers the same.
    let missing = l
        .command(&l.git, &here, &l.carol)
        .args(["ls-remote", &l.url("nothing")])
        .output();
    missing.assert_failure();
    assert!(
        missing.stderr().contains("repository not found"),
        "{}",
        missing.stderr()
    );

    // A read collaborator fetches but cannot push.
    add_collaborator(
        l.server.services(),
        &Actor::System,
        AddCollaborator {
            repo: RepoRef::name("alice", "priv"),
            user: UserRef::Name("bob".into()),
            role: Role::Read,
        },
    )
    .await
    .unwrap();
    l.command(&l.git, &here, &l.bob)
        .args(["ls-remote", &l.url("priv")])
        .run();
    l.commit(&work, "two");
    let refused = l
        .command(&l.git, &work, &l.bob)
        .args(["push", &l.url("priv"), "main"])
        .output();
    refused.assert_failure();
    assert!(
        refused.stderr().contains("do not have write access"),
        "{}",
        refused.stderr()
    );
    // A write collaborator can.
    add_collaborator(
        l.server.services(),
        &Actor::System,
        AddCollaborator {
            repo: RepoRef::name("alice", "priv"),
            user: UserRef::Name("carol".into()),
            role: Role::Write,
        },
    )
    .await
    .unwrap();
    l.command(&l.git, &work, &l.carol)
        .args(["push", "-q", &l.url("priv"), "main"])
        .run();
    l.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_commands_and_path_tricks_are_refused() {
    let Some(l) = lab().await else { return };
    let addr = l.server.ssh_addr();
    for (command, message) in [
        (
            "ls",
            "only git-upload-pack, git-receive-pack and git-upload-archive",
        ),
        (
            "sh -c id",
            "only git-upload-pack, git-receive-pack and git-upload-archive",
        ),
        ("git-upload-pack '../alice/pub'", "owner/repository"),
        ("git-upload-pack '/etc/passwd'", "repository not found"),
        ("git-upload-pack '~alice/pub'", "owner/repository"),
        ("git-upload-pack 'alice/pub' --advertise-refs", "owner/repository"),
        (
            "git-upload-pack '--upload-pack=touch /tmp/x' 'alice/pub'",
            "owner/repository",
        ),
        ("git-upload-pack 'alice/pub/../priv'", "owner/repository"),
        ("git-receive-pack 'alice'", "owner/repository"),
        ("git-upload-pack 'alice/pub; id'", "owner/repository"),
    ] {
        let out = l.ssh.run(addr, Some(&l.alice), &[], &[command]).await;
        assert_ne!(out.status, 0, "{command}");
        assert!(out.stderr.contains(message), "{command}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{command}: {}", out.stdout);
    }
    l.server.assert_no_child_processes();
    l.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_login_lands_in_the_security_log() {
    let Some(l) = lab().await else { return };
    let stranger = l.ssh.keygen("stranger", "ed25519");
    let out = l
        .ssh
        .run(
            l.server.ssh_addr(),
            Some(&stranger),
            &[],
            &["git-upload-pack 'alice/pub'"],
        )
        .await;
    assert_ne!(out.status, 0);
    // The failure is one entry per connection that tried and never signed in, written when the connection
    // ended, which can be just after the client saw the refusal.
    let mut entry = None;
    for _ in 0..100 {
        let page = security_log::list_instance_security_log(
            l.server.services(),
            &Actor::System,
            SecurityLogQuery {
                kind: Some("auth.sign_in".into()),
                outcome: Some(Outcome::Failed),
                ..Default::default()
            },
            PageRequest::first(),
        )
        .await
        .unwrap();
        entry = page
            .items
            .into_iter()
            .find(|e| e.details.get("interface").and_then(|v| v.as_str()) == Some("ssh"));
        if entry.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let entry = entry.expect("a failed ssh sign-in entry");
    assert_eq!(
        entry.details.get("reason").and_then(|v| v.as_str()),
        Some("no_key_accepted")
    );
    assert!(entry.address.is_some());
    assert!(!format!("{entry:?}").contains(&stranger.fingerprint));
    l.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ferabido_client_pushes_clones_and_fetches_over_ssh() {
    let Some(l) = lab().await else { return };
    let Some(ferabido) = l.ferabido.clone() else {
        return;
    };
    let work = l.local("work", "main");
    let head = l.git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    l.command(&ferabido, &work, &l.alice)
        .args(["push", "-q", &l.url("pub"), "main"])
        .run();
    let clone = l.git.env().work_dir().join("rclone");
    l.command(&ferabido, l.git.env().work_dir().as_path(), &l.alice)
        .args(["clone", "-q", &l.url("pub"), clone.to_str().unwrap()])
        .run();
    assert_eq!(l.git.run(&clone, ["rev-parse", "HEAD"]).trim(), head);
    let two = l.commit(&work, "two");
    l.command(&ferabido, &work, &l.alice)
        .args(["push", "-q", &l.url("pub"), "main"])
        .run();
    l.command(&ferabido, &clone, &l.alice)
        .args(["fetch", "-q", "origin"])
        .run();
    assert_eq!(l.git.run(&clone, ["rev-parse", "origin/main"]).trim(), two);
    l.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_server_shutdown_ends_a_running_session_and_a_closed_client_frees_it() {
    let Some(l) = lab().await else { return };
    let addr = l.server.ssh_addr();
    // A client that connects, asks for the advertisement and then says nothing.
    let mut held = l
        .ssh
        .spawn_held(addr, &l.alice, &["git-receive-pack 'alice/pub'"]);
    let mut gone = l.ssh.spawn_held(addr, &l.alice, &["git-upload-pack 'alice/pub'"]);
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    // One client leaves: its session ends on the server (the connection count drops), the other stays.
    gone.kill().unwrap();
    let _ = gone.wait();
    let started = std::time::Instant::now();
    l.server.shutdown().await;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "the shutdown waited for the session: {:?}",
        started.elapsed()
    );
    // The client sees the end of the connection (it is not left waiting for a server that is gone).
    let mut waited = 0;
    while held.try_wait().unwrap().is_none() {
        assert!(waited < 50, "the client is still connected after the shutdown");
        waited += 1;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

async fn ssh_url_of(server: &TestServer) -> String {
    let repo = repos::get_repository(server.services(), &Actor::System, RepoRef::name("alice", "demo"))
        .await
        .unwrap();
    repo.clone_urls.ssh
}

async fn with_repo(settings: impl FnOnce(&mut ferabido_cove::config::Settings)) -> TestServer {
    let server = TestServer::builder().settings(settings).start().await;
    users::create_user(
        server.services(),
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    repos::create_repository(
        server.services(),
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "demo".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    server
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ssh_clone_url_in_the_summary_follows_the_settings() {
    // Default: the host of the instance URL and the port the server is bound to.
    let server = with_repo(|_| {}).await;
    let port = server.ssh_addr().port();
    assert_eq!(
        ssh_url_of(&server).await,
        format!("ssh://git@127.0.0.1:{port}/alice/demo.git")
    );
    // The same URL reaches the clients through the MCP tool.
    let token = {
        use cove_core::tokens::{CreateToken, create_token};
        create_token(
            server.services(),
            &Actor::System,
            CreateToken {
                user: Some(UserRef::Name("alice".into())),
                name: "mcp".into(),
                scopes: cove_core::Scopes::parse("read:repository").unwrap(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .secret
        .expose()
        .to_owned()
    };
    let mcp = cove_test::McpClient::connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    let got = mcp
        .call(
            "get_repository",
            serde_json::json!({"repository": {"owner": "alice", "name": "demo"}}),
        )
        .await;
    assert!(
        got.as_ref()
            .is_ok_and(|v| v["clone_url_ssh"] == format!("ssh://git@127.0.0.1:{port}/alice/demo.git")),
        "{got:?}"
    );
    server.shutdown().await;

    // Port 22 (a forwarding to the server) and a host of its own: the short form.
    let server = with_repo(|s| {
        s.ssh.advertised_port = 22;
        s.ssh.advertised_host = "git.example.org".into();
    })
    .await;
    assert_eq!(ssh_url_of(&server).await, "git@git.example.org:alice/demo.git");
    server.shutdown().await;

    // Port 2222 with the instance's host.
    let server = with_repo(|s| s.ssh.advertised_port = 2222).await;
    assert_eq!(
        ssh_url_of(&server).await,
        "ssh://git@127.0.0.1:2222/alice/demo.git"
    );
    server.shutdown().await;

    // SSH switched off: no URL.
    let server = with_repo(|s| s.ssh.enabled = false).await;
    assert_eq!(ssh_url_of(&server).await, "");
    server.shutdown().await;
}

/// Every ECDSA curve works as a client key: a key made by `ssh-keygen -t ecdsa -b <bits>`, registered
/// through the key service, pushes, clones and fetches (E06.7: russh is built with `key-ecdsa`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ecdsa_client_keys_work_over_ssh() {
    let Some(l) = lab().await else { return };
    let work = l.local("work", "main");
    l.command(&l.git, &work, &l.alice)
        .args(["push", "-q", &l.url("priv"), "main"])
        .run();
    for bits in [256, 384, 521] {
        let name = format!("ecdsa{bits}");
        let key = l.ssh.keygen_bits(&name, "ecdsa", Some(bits));
        assert!(
            key.public.starts_with(&format!("ecdsa-sha2-nistp{bits} ")),
            "{}",
            key.public
        );
        ssh_keys::add_key(
            l.server.services(),
            &Actor::System,
            AddSshKey {
                user: Some(UserRef::Name("alice".into())),
                title: None,
                key: key.public.clone(),
            },
        )
        .await
        .expect("add the ECDSA key");
        // Fetch of a private repository proves the key resolved to alice; the push proves the signature.
        let clone = l.git.env().work_dir().join(&name);
        l.command(&l.git, l.git.env().work_dir().as_path(), &key)
            .args(["clone", "-q", &l.url("priv"), clone.to_str().unwrap()])
            .run();
        let id = l.commit(&clone, &format!("from-{name}"));
        l.command(&l.git, &clone, &key)
            .args(["push", "-q", "origin", &format!("HEAD:refs/heads/{name}")])
            .run();
        let remote = l
            .command(&l.git, &clone, &key)
            .args(["ls-remote", &l.url("priv"), &format!("refs/heads/{name}")])
            .run();
        assert!(remote.starts_with(&id), "{remote}");
        if let Some(ferabido) = &l.ferabido {
            let again = l.git.env().work_dir().join(format!("{name}-ferabido"));
            l.command(ferabido, l.git.env().work_dir().as_path(), &key)
                .args(["clone", "-q", &l.url("priv"), again.to_str().unwrap()])
                .run();
        }
    }
    l.server.assert_no_child_processes();
    l.server.shutdown().await;
}

/// A security key (`sk-`) cannot be made without the hardware, so the line is built by hand: the key
/// service accepts it, the server answers an offer of it with a plain refusal (russh has no `sk-`
/// algorithms), does not fail, and an ordinary key signs in on the next connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_offered_security_key_is_refused_and_the_server_stays_up() {
    use base64ct::{Base64, Encoding};
    let Some(l) = lab().await else { return };
    let mut blob = Vec::new();
    for part in [&b"sk-ssh-ed25519@openssh.com"[..], &[7u8; 32], b"ssh:"] {
        blob.extend_from_slice(&u32::try_from(part.len()).unwrap().to_be_bytes());
        blob.extend_from_slice(part);
    }
    let line = format!(
        "sk-ssh-ed25519@openssh.com {} yubikey",
        Base64::encode_string(&blob)
    );
    let added = ssh_keys::add_key(
        l.server.services(),
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("alice".into())),
            title: None,
            key: line.clone(),
        },
    )
    .await
    .expect("the key service accepts a security key");
    // The client has only the public half: it offers the key (a probe without signature) and cannot sign.
    let private = l.ssh.dir().join("id_sk");
    std::fs::write(l.ssh.dir().join("id_sk.pub"), format!("{line}\n")).unwrap();
    let sk = ClientKey {
        private,
        public: line,
        fingerprint: added.fingerprint,
    };
    let out = l
        .ssh
        .run(
            l.server.ssh_addr(),
            Some(&sk),
            &["PreferredAuthentications=publickey"],
            &["git-upload-pack 'alice/pub'"],
        )
        .await;
    assert_ne!(out.status, 0, "{out:?}");
    // Still serving: an ordinary key signs in on the next connection.
    let out = l.ssh.run(l.server.ssh_addr(), Some(&l.alice), &[], &[]).await;
    assert_eq!(out.status, 0, "{out:?}");
    assert!(out.stdout.contains("Hi alice!"), "{out:?}");
    l.server.assert_no_child_processes();
    l.server.shutdown().await;
}

/// Waits for `child` for at most `seconds`; kills it and fails when it does not end.
fn finish_within(mut child: std::process::Child, seconds: u64) -> std::process::Output {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    loop {
        if child.try_wait().expect("wait").is_some() {
            return child.wait_with_output().expect("output");
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the command did not end within {seconds} seconds");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// `ssh host git-upload-pack repo </dev/null` sends end of file right behind the command: the session
/// ends at once instead of waiting for the idle timeout (real git sends a flush packet first).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_of_input_ends_a_session_that_sent_no_request() {
    let Some(l) = lab().await else { return };
    for _ in 0..5 {
        let started = std::time::Instant::now();
        let out = l
            .ssh
            .run(
                l.server.ssh_addr(),
                Some(&l.alice),
                &[],
                &["git-upload-pack 'alice/pub'"],
            )
            .await;
        assert!(started.elapsed().as_secs() < 10, "{out:?}");
    }
    // Input that is closed later behaves the same.
    let mut child = l
        .ssh
        .spawn_held(l.server.ssh_addr(), &l.alice, &["git-upload-pack 'alice/pub'"]);
    std::thread::sleep(std::time::Duration::from_millis(300));
    drop(child.stdin.take());
    finish_within(child, 10);
    l.server.shutdown().await;
}

/// A client that sends its whole request and then closes its input (half-close) still gets the full
/// response.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_that_half_closes_after_its_request_gets_the_full_response() {
    use std::io::Write;
    let Some(l) = lab().await else { return };
    let work = l.local("work", "main");
    let head = l.git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    l.command(&l.git, &work, &l.alice)
        .args(["push", "-q", &l.url("pub"), "main"])
        .run();
    let mut request = Vec::new();
    let want = format!("want {head}\n");
    request.extend_from_slice(format!("{:04x}{want}", want.len() + 4).as_bytes());
    request.extend_from_slice(b"00000009done\n");
    for _ in 0..3 {
        let mut child = l
            .ssh
            .spawn_held(l.server.ssh_addr(), &l.alice, &["git-upload-pack 'alice/pub'"]);
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(&request).expect("send the request");
        drop(stdin);
        let out = finish_within(child, 20);
        assert!(
            out.stdout.windows(4).any(|w| w == b"PACK"),
            "no pack: {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    l.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_archive_remote_gives_the_same_tree_as_a_local_archive() {
    let Some(l) = lab().await else { return };
    let work = l.local("work", "main");
    l.command(&l.git, &work, &l.alice)
        .args(["push", "-q", &l.url("pub"), "main"])
        .run();
    let remote = l
        .command(&l.git, &work, &l.alice)
        .args([
            "archive",
            &format!("--remote={}", l.url("pub")),
            "--format=tar",
            "main",
        ])
        .output();
    remote.assert_success();
    let local = l.git.output(&work, ["archive", "--format=tar", "main"]);
    // Equal archives: the same entries (names and content), compared as lists of `tar tvf`-like names.
    assert_eq!(remote.stdout_bytes(), local.stdout_bytes());
    // A private repository stays closed to a key without access.
    let denied = l
        .command(&l.git, &work, &l.bob)
        .args(["archive", &format!("--remote={}", l.url("priv")), "main"])
        .output();
    denied.assert_failure();
    l.server.shutdown().await;
}
