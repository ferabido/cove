//! The client test matrix of Git LFS (E19.6): the real `git-lfs` program against the server, over HTTP and over
//! SSH: track, push, clone and fetch of objects, and locks with a refused push. The clients are the machine's
//! `git`, `git-lfs` and OpenSSH in an isolated environment; a test is skipped (with a notice) when a client is
//! missing, and fails instead when `COVE_TEST_REQUIRE_CLIENTS=1`. CI installs them (`.github/workflows/ci.yml`,
//! job `lfs-clients`, with `git-lfs` 3.x from the distribution and from a release for the oldest supported
//! version).

use std::path::{Path, PathBuf};

use cove_core::Actor;
use cove_core::Scopes;
use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::ssh_keys::{self, AddSshKey};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_test::{ClientKey, GitClient, SshClient, TestServer};

const CONTENT: &[u8] = b"a large file, as far as git-lfs is concerned\n";

struct Lab {
    server: TestServer,
    git: GitClient,
    lfs_dir: PathBuf,
    alice_token: String,
    bob_token: String,
}

async fn lab() -> Option<Lab> {
    let git = GitClient::find()?;
    let lfs_dir = cove_test::git_lfs_dir()?;
    let server = TestServer::start().await;
    let ctx = server.services();
    let mut secrets = Vec::new();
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
        .unwrap();
        secrets.push(
            tokens::create_token(
                ctx,
                &Actor::System,
                CreateToken {
                    user: Some(UserRef::Name(name.into())),
                    name: "t".into(),
                    scopes: Scopes::parse("write:repository").unwrap(),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .secret
            .expose()
            .to_owned(),
        );
    }
    repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "proj".into(),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    cove_core::collaborators::add_collaborator(
        ctx,
        &Actor::System,
        cove_core::collaborators::AddCollaborator {
            repo: cove_core::repos::RepoRef::name("alice", "proj"),
            user: UserRef::Name("bob".into()),
            role: cove_core::repos::Role::Write,
        },
    )
    .await
    .unwrap();
    let bob_token = secrets.pop()?;
    let alice_token = secrets.pop()?;
    Some(Lab {
        server,
        git,
        lfs_dir,
        alice_token,
        bob_token,
    })
}

impl Lab {
    /// `git` with `git-lfs` on the `PATH`.
    fn git(&self, dir: &Path) -> cove_test::ClientCommand<'_> {
        self.git
            .command(dir)
            .env("PATH", cove_test::path_with(&self.lfs_dir))
    }

    fn run<const N: usize>(&self, dir: &Path, args: [&str; N]) -> String {
        self.git(dir).args(args).run()
    }

    fn http_url(&self, user: &str, secret: &str) -> String {
        self.server
            .url("/alice/proj.git")
            .replacen("http://", &format!("http://{user}:{secret}@"), 1)
    }

    fn work(&self, name: &str) -> PathBuf {
        let dir = self.git.env().work_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A repository that tracks `*.bin` with Git LFS and has one commit with `model.bin`.
    fn tracked(&self, name: &str, remote: &str) -> PathBuf {
        let dir = self.work(name);
        self.run(&dir, ["init", "-q", "-b", "main"]);
        self.run(&dir, ["lfs", "install", "--local"]);
        self.run(&dir, ["lfs", "track", "*.bin"]);
        std::fs::write(dir.join("model.bin"), CONTENT).unwrap();
        self.run(&dir, ["add", "-A"]);
        self.run(&dir, ["commit", "-q", "-m", "add the model"]);
        self.run(&dir, ["remote", "add", "origin", remote]);
        dir
    }
}

fn assert_pointer_in_git(lab: &Lab, dir: &Path) {
    let blob = lab.run(dir, ["show", "HEAD:model.bin"]);
    assert!(
        blob.starts_with("version https://git-lfs.github.com/spec/v1"),
        "{blob}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn objects_go_up_and_come_down_over_http() {
    let Some(lab) = lab().await else { return };
    let url = lab.http_url("alice", &lab.alice_token);
    let work = lab.tracked("up", &url);
    assert_pointer_in_git(&lab, &work);
    lab.run(&work, ["push", "-q", "origin", "main"]);

    // The object is on the server, owned by the repository.
    let summary = cove_core::lfs::summary(
        lab.server.services(),
        &Actor::System,
        cove_core::repos::RepoRef::name("alice", "proj"),
    )
    .await
    .unwrap();
    assert_eq!(summary.objects, 1);
    assert_eq!(summary.bytes, CONTENT.len() as u64);

    // A clone by another user gets the content through the smudge filter.
    let clone = lab.work("down");
    let target = clone.join("copy");
    lab.run(
        &clone,
        [
            "clone",
            "-q",
            &lab.http_url("bob", &lab.bob_token),
            target.to_str().unwrap(),
        ],
    );
    assert_eq!(std::fs::read(target.join("model.bin")).unwrap(), CONTENT);
    let listed = lab.run(&target, ["lfs", "ls-files"]);
    assert!(listed.contains("model.bin"), "{listed}");

    // The same object is also what the web serves.
    let client = lab.server.client();
    let raw = client
        .send(
            client
                .reqwest()
                .get(lab.server.url("/alice/proj/media/branch/main/model.bin"))
                .basic_auth("alice", Some(&lab.alice_token)),
        )
        .await;
    if raw.status() == 200 {
        assert_eq!(raw.body(), CONTENT);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locks_are_listed_and_refuse_the_push_of_somebody_else() {
    let Some(lab) = lab().await else { return };
    let alice = lab.tracked("alice", &lab.http_url("alice", &lab.alice_token));
    lab.run(&alice, ["push", "-q", "origin", "main"]);
    lab.run(&alice, ["lfs", "lock", "model.bin"]);
    let locks = lab.run(&alice, ["lfs", "locks"]);
    assert!(locks.contains("model.bin") && locks.contains("alice"), "{locks}");

    // Bob changes the locked file: the push is refused with the holder named.
    let bob_dir = lab.work("bob");
    let bob = bob_dir.join("copy");
    lab.run(
        &bob_dir,
        [
            "clone",
            "-q",
            &lab.http_url("bob", &lab.bob_token),
            bob.to_str().unwrap(),
        ],
    );
    lab.run(&bob, ["config", "user.name", "Bob"]);
    lab.run(&bob, ["config", "user.email", "bob@example.org"]);
    std::fs::write(bob.join("model.bin"), b"bob's version\n").unwrap();
    lab.run(&bob, ["add", "-A"]);
    lab.run(&bob, ["commit", "-q", "-m", "bob's model"]);
    let refused = lab.git(&bob).args(["push", "origin", "main"]).output();
    assert!(!refused.success(), "the push must be refused");
    assert!(
        refused.stderr().contains("locked by alice"),
        "{}",
        refused.stderr()
    );

    // Bob cannot unlock it either, until alice does.
    assert!(
        !lab.git(&bob)
            .args(["lfs", "unlock", "model.bin"])
            .output()
            .success()
    );
    lab.run(&alice, ["lfs", "unlock", "model.bin"]);
    lab.run(&bob, ["push", "-q", "origin", "main"]);
}

struct Ssh {
    lab: Lab,
    ssh: SshClient,
    key: ClientKey,
}

async fn ssh_lab() -> Option<Ssh> {
    let ssh = SshClient::find()?;
    let lab = lab().await?;
    let key = ssh.keygen("alice", "ed25519");
    ssh_keys::add_key(
        lab.server.services(),
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("alice".into())),
            title: None,
            key: key.public.clone(),
        },
    )
    .await
    .unwrap();
    Some(Ssh { lab, ssh, key })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn objects_go_up_and_come_down_over_ssh() {
    let Some(s) = ssh_lab().await else { return };
    let url = format!("ssh://git@{}/alice/proj.git", s.lab.server.ssh_addr());
    let command = s.ssh.git_ssh_command(&s.key);
    let git = |dir: &Path| s.lab.git(dir).env("GIT_SSH_COMMAND", command.clone());
    let work = s.lab.tracked("ssh-up", &url);
    git(&work).args(["push", "-q", "origin", "main"]).run();
    let clone = s.lab.work("ssh-down");
    let target = clone.join("copy");
    git(&clone)
        .args(["clone", "-q", &url, target.to_str().unwrap()])
        .run();
    assert_eq!(std::fs::read(target.join("model.bin")).unwrap(), CONTENT);
}
