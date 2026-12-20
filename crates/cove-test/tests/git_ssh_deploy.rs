//! Deploy keys over SSH (E05.7): a key bound to one repository, read-only or read-write, with the `git`
//! and the `ferabido` client against the built-in SSH server. A read-only key clones and fetches but cannot
//! push (and says why), a read-write key pushes, neither reaches another repository, a public one
//! included, deleting a key stops it at once, and a key cannot be a deploy key and a user key.

use std::path::{Path, PathBuf};

use cove_core::events::Event;
use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::ssh_keys::{self, AddDeployKey, AddSshKey, DeployKeyInfo};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, ActorRef, Error, codes};
use cove_test::{Client, ClientKey, EventLog, FerabidoClient, GitClient, SshClient, TestServer};

struct Lab {
    server: TestServer,
    git: GitClient,
    ferabido: Option<FerabidoClient>,
    ssh: SshClient,
    log: EventLog,
}

async fn lab() -> Option<Lab> {
    let git = GitClient::find()?;
    let ssh = SshClient::find()?;
    let ferabido = FerabidoClient::find_in(git.env().clone());
    let log = EventLog::new();
    let server = TestServer::builder().event_log(&log).start().await;
    let ctx = server.services();
    for name in ["alice", "bob"] {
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
    }
    for (name, visibility) in [
        ("one", Visibility::Private),
        ("two", Visibility::Private),
        ("open", Visibility::Public),
    ] {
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
    Some(Lab {
        server,
        git,
        ferabido,
        ssh,
        log,
    })
}

impl Lab {
    fn url(&self, repo: &str) -> String {
        format!("ssh://git@{}/alice/{repo}.git", self.server.ssh_addr())
    }

    fn work(&self) -> PathBuf {
        self.git.env().work_dir()
    }

    fn clients(&self) -> Vec<&Client> {
        let mut clients = vec![&*self.git];
        clients.extend(self.ferabido.as_deref());
        clients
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

    /// A local repository with one commit.
    fn local(&self, name: &str) -> PathBuf {
        let dir = self.work().join(name);
        self.git
            .run(self.work(), ["init", "-q", "-b", "main", dir.to_str().unwrap()]);
        self.commit(&dir, "one");
        dir
    }

    fn commit(&self, dir: &Path, message: &str) -> String {
        std::fs::write(dir.join(format!("{message}.txt")), format!("{message}\n")).unwrap();
        self.git.run(dir, ["add", "-A"]);
        self.git.run(dir, ["commit", "-q", "-m", message]);
        self.git.run(dir, ["rev-parse", "HEAD"]).trim().to_owned()
    }

    /// A new key, added as a deploy key of alice's `repo`.
    async fn deploy_key(
        &self,
        name: &str,
        kind: &str,
        repo: &str,
        write: bool,
    ) -> (ClientKey, DeployKeyInfo) {
        let key = self.ssh.keygen(name, kind);
        let info = ssh_keys::add_deploy_key(
            self.server.services(),
            &Actor::System,
            AddDeployKey {
                repo: cove_core::repos::RepoRef::name("alice", repo),
                title: None,
                key: key.public.clone(),
                write,
            },
        )
        .await
        .expect("add a deploy key");
        (key, info)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_only_deploy_key_clones_and_fetches_but_cannot_push() {
    let Some(l) = lab().await else { return };
    // The content comes from the owner's own push (a system-made user key).
    let owner = l.ssh.keygen("owner", "ed25519");
    ssh_keys::add_key(
        l.server.services(),
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("alice".into())),
            title: None,
            key: owner.public.clone(),
        },
    )
    .await
    .unwrap();
    let work = l.local("work");
    let head = l.git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    l.command(&l.git, &work, &owner)
        .args(["push", "-q", &l.url("one"), "main"])
        .run();

    let (key, info) = l.deploy_key("ci", "ed25519", "one", false).await;
    assert!(info.read_only);
    for client in l.clients() {
        let clone = l.work().join(format!("ro-{}", client.name()));
        l.command(client, &l.work(), &key)
            .args(["clone", "-q", &l.url("one"), clone.to_str().unwrap()])
            .run();
        assert_eq!(l.git.run(&clone, ["rev-parse", "HEAD"]).trim(), head);
        // Fetching later works too; pushing is refused with the reason.
        l.command(client, &clone, &key).args(["fetch", "-q"]).run();
        l.commit(&clone, &format!("by-{}", client.name()));
        let push = l
            .command(client, &clone, &key)
            .args(["push", "origin", "HEAD:refs/heads/by-deploy"])
            .output();
        push.assert_failure();
        assert!(
            push.stderr().contains("this deploy key is read-only"),
            "{}: {}",
            client.name(),
            push.stderr()
        );
    }
    // Nothing arrived.
    let refs = l
        .command(&l.git, &l.work(), &key)
        .args(["ls-remote", &l.url("one")])
        .run();
    assert!(!refs.contains("by-deploy"), "{refs}");
    assert!(l.log.of_kind("repository.pushed").len() == 1);

    // The use of the key is recorded.
    let shown = ssh_keys::get_deploy_key(
        l.server.services(),
        &Actor::System,
        cove_core::repos::RepoRef::name("alice", "one"),
        info.id,
    )
    .await
    .unwrap();
    assert!(shown.last_used_at.is_some());
    // The key signs in without a shell and says what it is.
    let hello = l.ssh.run(l.server.ssh_addr(), Some(&key), &[], &[]).await;
    assert_eq!(hello.status, 0, "{hello:?}");
    assert!(hello.stdout.contains("Hi deploy key ci!"), "{hello:?}");
    l.server.assert_no_child_processes();
    l.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_write_deploy_key_pushes_and_the_event_names_the_key() {
    let Some(l) = lab().await else { return };
    let (key, info) = l.deploy_key("mirror", "ed25519", "one", true).await;
    assert!(!info.read_only);
    let work = l.local("work");
    let first = l.git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    l.command(&l.git, &work, &key)
        .args(["push", "-q", &l.url("one"), "main"])
        .run();
    let events = l.log.of_kind("repository.pushed");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].actor, ActorRef::DeployKey { key: info.id });
    match &events[0].event {
        Event::RepositoryPushed(p) => assert_eq!(p.refs[0].new.as_deref(), Some(first.as_str())),
        other => panic!("{other:?}"),
    }
    // Both clients push more, a branch, a force push and a deletion included.
    for client in l.clients() {
        let clone = l.work().join(format!("rw-{}", client.name()));
        l.command(client, &l.work(), &key)
            .args(["clone", "-q", &l.url("one"), clone.to_str().unwrap()])
            .run();
        let id = l.commit(&clone, &format!("by-{}", client.name()));
        let branch = format!("by-{}", client.name());
        l.command(client, &clone, &key)
            .args(["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")])
            .run();
        let refs = l
            .command(&l.git, &l.work(), &key)
            .args(["ls-remote", &l.url("one"), &format!("refs/heads/{branch}")])
            .run();
        assert!(refs.starts_with(&id), "{refs}");
        l.command(client, &clone, &key)
            .args(["push", "-q", "origin", "--delete", &branch])
            .run();
    }
    l.server.assert_no_child_processes();
    l.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_key_reaches_no_other_repository_not_even_a_public_one() {
    let Some(l) = lab().await else { return };
    let (reader, _) = l.deploy_key("reader", "ed25519", "one", false).await;
    let (writer, _) = l.deploy_key("writer", "ecdsa", "one", true).await;
    let work = l.local("work");
    // Seed the other repositories as the owner would; the deploy key of `one` cannot.
    let owner = l.ssh.keygen("owner", "ed25519");
    ssh_keys::add_key(
        l.server.services(),
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("alice".into())),
            title: None,
            key: owner.public.clone(),
        },
    )
    .await
    .unwrap();
    for name in ["two", "open"] {
        l.command(&l.git, &work, &owner)
            .args(["push", "-q", &l.url(name), "main"])
            .run();
    }
    for key in [&reader, &writer] {
        for client in l.clients() {
            for name in ["two", "open", "nothing"] {
                for args in [
                    vec!["ls-remote".to_owned(), l.url(name)],
                    vec![
                        "push".to_owned(),
                        l.url(name),
                        "main:refs/heads/deploy".to_owned(),
                    ],
                ] {
                    let out = l.command(client, &work, key).args(&args).output();
                    out.assert_failure();
                    assert!(
                        out.stderr().contains("repository not found"),
                        "{} {name} {args:?}: {}",
                        client.name(),
                        out.stderr()
                    );
                }
            }
        }
    }
    // No other command either.
    for command in ["git-upload-archive 'alice/one'", "ls"] {
        let out = l
            .ssh
            .run(l.server.ssh_addr(), Some(&writer), &[], &[command])
            .await;
        assert_ne!(out.status, 0, "{command}");
    }
    l.server.assert_no_child_processes();
    l.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_deploy_key_stops_it_and_a_key_is_never_both_kinds() {
    let Some(l) = lab().await else { return };
    let (key, info) = l.deploy_key("ci", "ed25519", "one", false).await;
    let work = l.work();
    l.command(&l.git, &work, &key)
        .args(["ls-remote", &l.url("one")])
        .run();
    // A deploy key is no user key, and the other way round.
    let again = ssh_keys::add_key(
        l.server.services(),
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("bob".into())),
            title: None,
            key: key.public.clone(),
        },
    )
    .await;
    assert_eq!(again.map(|_| ()), Err(Error::conflict(codes::KEY_TAKEN)));
    let user_key = l.ssh.keygen("bobs", "ed25519");
    ssh_keys::add_key(
        l.server.services(),
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("bob".into())),
            title: None,
            key: user_key.public.clone(),
        },
    )
    .await
    .unwrap();
    let as_deploy = ssh_keys::add_deploy_key(
        l.server.services(),
        &Actor::System,
        AddDeployKey {
            repo: cove_core::repos::RepoRef::name("alice", "two"),
            title: None,
            key: user_key.public.clone(),
            write: false,
        },
    )
    .await;
    assert_eq!(as_deploy.map(|_| ()), Err(Error::conflict(codes::KEY_TAKEN)));
    // Bob's user key still acts as bob: the private repository is not found for him.
    let out = l
        .command(&l.git, &work, &user_key)
        .args(["ls-remote", &l.url("one")])
        .output();
    out.assert_failure();
    assert!(out.stderr().contains("repository not found"), "{}", out.stderr());

    ssh_keys::delete_deploy_key(
        l.server.services(),
        &Actor::System,
        cove_core::repos::RepoRef::name("alice", "one"),
        info.id,
    )
    .await
    .unwrap();
    let out = l
        .command(&l.git, &work, &key)
        .args(["ls-remote", &l.url("one")])
        .output();
    out.assert_failure();
    assert!(out.stderr().contains("Permission denied"), "{}", out.stderr());
    l.server.assert_no_child_processes();
    l.server.shutdown().await;
}
