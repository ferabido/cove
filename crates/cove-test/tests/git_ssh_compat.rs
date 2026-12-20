//! Client compatibility over SSH (E06.11). The matrix of `git_http_compat.rs` (E06.6) over the built-in SSH
//! server with the `git` and the `ferabido` client: protocol v0 and v2, shallow and partial clones, a 100 MB
//! pack, 10,000 references, force push and reference deletion, a SHA-256 repository, concurrent pushes to
//! the same and to different references, and the repository settings seen from the git side (E05.6). Added
//! for SSH: a wrong key, a key of another user on a private repository, a key that was deleted, ECDSA and
//! RSA keys, and 32 parallel sessions. The access matrix over SSH is `tests/access_matrix.rs`.
//!
//! The clients run through an isolated OpenSSH (`GIT_SSH_COMMAND`, set in their shared environment);
//! nothing of `~/.ssh` is read. The `ferabido` client is `COVE_TEST_FERABIDO` or `ferabido` on `PATH`; without it the
//! `ferabido` cells print a notice and are skipped. Every test asserts that the server started no child
//! process. The 100 MB pack is on by default; `COVE_TEST_SKIP_LARGE=1` leaves it out on a slow machine.

use std::path::{Path, PathBuf};

use cove_core::Actor;
use cove_core::repos::{self, CreateRepository, ObjectFormat, RepoRef, UpdateRepository, Visibility};
use cove_core::ssh_keys::{self, AddSshKey};
use cove_core::users::{self, CreateUser, UserRef};
use cove_test::{Client, ClientKey, FerabidoClient, GitClient, SshClient, TestServer};

struct Lab {
    server: TestServer,
    git: GitClient,
    ferabido: Option<FerabidoClient>,
    ssh: SshClient,
    bob: ClientKey,
}

async fn lab() -> Option<Lab> {
    let git = GitClient::find()?;
    let ssh = SshClient::find()?;
    let ferabido = FerabidoClient::find_in(git.env().clone());
    let server = TestServer::builder()
        .settings(|s| {
            // 32 parallel sessions come from one address.
            s.ssh.max_connections_per_address = 64;
            s.ssh.max_connections = 128;
        })
        .start()
        .await;
    let mut keys = Vec::new();
    for name in ["alice", "bob"] {
        users::create_user(
            server.services(),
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
        add_key(&server, name, &key).await;
        keys.push(key);
    }
    let bob = keys.pop()?;
    let alice = keys.pop()?;
    git.env().set_var("GIT_SSH_COMMAND", ssh.git_ssh_command(&alice));
    Some(Lab {
        server,
        git,
        ferabido,
        ssh,
        bob,
    })
}

async fn add_key(server: &TestServer, user: &str, key: &ClientKey) {
    ssh_keys::add_key(
        server.services(),
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name(user.into())),
            title: None,
            key: key.public.clone(),
        },
    )
    .await
    .expect("add the key");
}

impl Lab {
    async fn repo_with(&self, name: &str, format: ObjectFormat, visibility: Visibility) {
        repos::create_repository(
            self.server.services(),
            &Actor::System,
            CreateRepository {
                owner: Some(UserRef::Name("alice".into())),
                name: name.into(),
                visibility,
                object_format: format,
                ..Default::default()
            },
        )
        .await
        .expect("create the repository");
    }

    async fn repo(&self, name: &str, format: ObjectFormat) {
        self.repo_with(name, format, Visibility::Private).await;
    }

    /// The SSH URL of alice's repository `name`; `name` may be an old name.
    fn url(&self, name: &str) -> String {
        format!("ssh://git@{}/alice/{name}.git", self.server.ssh_addr())
    }

    /// `GIT_SSH_COMMAND` with another key.
    fn with_key(&self, key: &ClientKey) -> String {
        self.ssh.git_ssh_command(key)
    }

    fn work(&self) -> PathBuf {
        self.git.env().work_dir()
    }

    /// A local repository with `commits` commits of a few files each; `format` is `sha1` or `sha256`.
    fn local(&self, name: &str, format: &str, commits: usize) -> PathBuf {
        let dir = self.work().join(name);
        self.git.run(
            self.work(),
            [
                "init",
                "-q",
                "-b",
                "main",
                &format!("--object-format={format}"),
                dir.to_str().unwrap(),
            ],
        );
        for n in 0..commits {
            self.commit(&dir, &format!("c{n}"));
        }
        dir
    }

    fn commit(&self, dir: &Path, message: &str) -> String {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src").join(format!("{message}.txt")),
            format!("{message}\n").repeat(50),
        )
        .unwrap();
        std::fs::write(dir.join("README.md"), format!("# {message}\n")).unwrap();
        self.git.run(dir, ["add", "-A"]);
        self.git.run(dir, ["commit", "-q", "-m", message]);
        self.git.run(dir, ["rev-parse", "HEAD"]).trim().to_owned()
    }

    /// The `ferabido` client as a plain [`Client`], when it is installed.
    fn ferabido(&self) -> Option<&Client> {
        self.ferabido.as_deref()
    }

    /// Both clients, `git` first.
    fn clients(&self) -> Vec<&Client> {
        let mut clients = vec![&*self.git];
        clients.extend(self.ferabido());
        clients
    }

    /// The references of `name` as `client` sees them: `(name, id)`.
    fn ls_remote(&self, client: &Client, name: &str) -> Vec<(String, String)> {
        client
            .run(self.work(), ["ls-remote", &self.url(name)])
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(id, name)| (name.to_owned(), id.to_owned()))
            .collect()
    }

    fn finish(&self) {
        self.server.assert_no_child_processes();
    }
}

fn id_of(refs: &[(String, String)], name: &str) -> Option<String> {
    refs.iter().find(|(n, _)| n == name).map(|(_, id)| id.clone())
}

fn version(v: &str) -> String {
    format!("protocol.version={v}")
}

/// A reproducible stream of bytes that does not compress (xorshift64*).
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        out.extend_from_slice(&state.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes());
    }
    out.truncate(len);
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_clients_push_clone_and_fetch_with_protocol_v0_and_v2() {
    let Some(lab) = lab().await else { return };
    lab.repo("demo", ObjectFormat::Sha1).await;
    let local = lab.local("local", "sha1", 3);
    lab.git.run(&local, ["tag", "v1"]);
    lab.git
        .run(&local, ["push", "-q", &lab.url("demo"), "main", "v1"]);
    for client in lab.clients() {
        for v in ["0", "2"] {
            let name = format!("{}-v{v}", client.name());
            let clone = lab.work().join(&name);
            client.run(
                lab.work(),
                [
                    "-c",
                    &version(v),
                    "clone",
                    "-q",
                    &lab.url("demo"),
                    clone.to_str().unwrap(),
                ],
            );
            assert_eq!(
                client.run(&clone, ["rev-parse", "HEAD"]),
                lab.git.run(&local, ["rev-parse", "HEAD"]),
                "{name}"
            );
            assert_eq!(client.run(&clone, ["tag"]).trim(), "v1", "{name}");
            lab.git.run(&clone, ["fsck", "--strict"]);

            // The client pushes a commit of its own (a branch per client and version), the other
            // client's clone fetches it.
            let branch = format!("by-{name}");
            std::fs::write(clone.join("new.txt"), &name).unwrap();
            client.run(&clone, ["add", "new.txt"]);
            client.run(&clone, ["commit", "-q", "-m", &name]);
            client.run(
                &clone,
                [
                    "-c",
                    &version(v),
                    "push",
                    "-q",
                    "origin",
                    &format!("HEAD:refs/heads/{branch}"),
                ],
            );
            let pushed = client.run(&clone, ["rev-parse", "HEAD"]);
            let other = lab.git.run(
                &local,
                [
                    "-c",
                    &version(v),
                    "fetch",
                    "-q",
                    &lab.url("demo"),
                    &format!("refs/heads/{branch}"),
                ],
            );
            drop(other);
            assert_eq!(lab.git.run(&local, ["rev-parse", "FETCH_HEAD"]), pushed, "{name}");
        }
    }
    lab.finish();
    lab.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ferabido_client_clones_shallow_and_partial() {
    let Some(lab) = lab().await else { return };
    let Some(ferabido) = lab.ferabido() else { return };
    lab.repo("demo", ObjectFormat::Sha1).await;
    let local = lab.local("local", "sha1", 4);
    lab.git.run(&local, ["push", "-q", &lab.url("demo"), "main"]);

    for v in ["0", "2"] {
        // Shallow.
        let shallow = lab.work().join(format!("shallow-v{v}"));
        ferabido.run(
            lab.work(),
            [
                "-c",
                &version(v),
                "clone",
                "-q",
                "--depth",
                "1",
                &lab.url("demo"),
                shallow.to_str().unwrap(),
            ],
        );
        assert_eq!(
            ferabido.run(&shallow, ["rev-list", "--count", "HEAD"]).trim(),
            "1",
            "v{v}"
        );
        // The git client reads what the ferabido client fetched.
        assert_eq!(
            lab.git
                .run(&shallow, ["rev-parse", "--is-shallow-repository"])
                .trim(),
            "true"
        );
        ferabido.run(&shallow, ["-c", &version(v), "fetch", "-q", "--deepen", "2"]);
        assert_eq!(
            ferabido.run(&shallow, ["rev-list", "--count", "HEAD"]).trim(),
            "3",
            "v{v}"
        );
        ferabido.run(&shallow, ["-c", &version(v), "fetch", "-q", "--unshallow"]);
        assert_eq!(
            ferabido.run(&shallow, ["rev-list", "--count", "HEAD"]).trim(),
            "4",
            "v{v}"
        );
    }

    // Partial: protocol v2 only (the filter is a v2 capability); the blobs stay out until they are needed.
    let partial = lab.work().join("partial");
    ferabido.run(
        lab.work(),
        [
            "clone",
            "-q",
            "--filter=blob:none",
            "--no-checkout",
            &lab.url("demo"),
            partial.to_str().unwrap(),
        ],
    );
    let missing = lab
        .git
        .run(&partial, ["rev-list", "--objects", "--missing=print", "--all"])
        .lines()
        .filter(|l| l.starts_with('?'))
        .count();
    assert!(missing > 0, "a partial clone leaves blobs out");
    ferabido.run(&partial, ["checkout", "-q", "main"]);
    assert!(partial.join("README.md").exists(), "the blob arrives on demand");
    lab.finish();
    lab.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_100_mb_pack_goes_up_and_comes_down_with_both_clients() {
    if std::env::var_os("COVE_TEST_SKIP_LARGE").is_some() {
        #[allow(clippy::print_stderr)]
        {
            eprintln!("COVE_TEST_SKIP_LARGE is set: the 100 MB pack is left out");
        }
        return;
    }
    let Some(lab) = lab().await else { return };
    lab.repo("big", ObjectFormat::Sha1).await;
    let local = lab.local("local", "sha1", 1);
    // Ten blobs of 10 MB that do not compress: the pack is about 100 MB.
    for n in 0..10u64 {
        std::fs::write(local.join(format!("blob{n}.bin")), noise(n + 1, 10 * 1024 * 1024)).unwrap();
    }
    lab.git.run(&local, ["add", "-A"]);
    lab.git.run(&local, ["commit", "-q", "-m", "big"]);
    let head = lab.git.run(&local, ["rev-parse", "HEAD"]);
    lab.git.run(&local, ["push", "-q", &lab.url("big"), "main"]);
    for client in lab.clients() {
        let clone = lab.work().join(format!("big-{}", client.name()));
        client.run(
            lab.work(),
            ["clone", "-q", &lab.url("big"), clone.to_str().unwrap()],
        );
        assert_eq!(
            client.run(&clone, ["rev-parse", "HEAD"]),
            head,
            "{}",
            client.name()
        );
        lab.git.run(&clone, ["fsck", "--connectivity-only"]);
        for n in 0..10u64 {
            assert_eq!(
                std::fs::read(clone.join(format!("blob{n}.bin"))).unwrap(),
                noise(n + 1, 10 * 1024 * 1024)
            );
        }
    }
    // The ferabido client pushes the same size to a second repository.
    if let Some(ferabido) = lab.ferabido() {
        lab.repo("big2", ObjectFormat::Sha1).await;
        ferabido.run(&local, ["push", "-q", &lab.url("big2"), "main"]);
        assert_eq!(
            id_of(&lab.ls_remote(&lab.git, "big2"), "refs/heads/main").unwrap(),
            head.trim()
        );
    }
    lab.finish();
    lab.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_thousand_references_are_advertised_cloned_and_deleted() {
    let Some(lab) = lab().await else { return };
    lab.repo("refs", ObjectFormat::Sha1).await;
    let local = lab.local("local", "sha1", 2);
    let head = lab.git.run(&local, ["rev-parse", "HEAD"]).trim().to_owned();
    let create: String = (0..10_000)
        .map(|n| format!("create refs/heads/b/{n:05} {head}\n"))
        .collect();
    lab.git
        .command(&local)
        .args(["update-ref", "--stdin"])
        .stdin(create)
        .run();
    lab.git.run(
        &local,
        [
            "push",
            "-q",
            &lab.url("refs"),
            "refs/heads/b/*:refs/heads/b/*",
            "main",
        ],
    );
    for client in lab.clients() {
        for v in ["0", "2"] {
            let refs = lab
                .git
                .run(lab.work(), ["-c", &version(v), "ls-remote", &lab.url("refs")]);
            let branches = refs.lines().filter(|l| l.contains("\trefs/heads/b/")).count();
            assert_eq!(branches, 10_000, "{} v{v}", client.name());
            let clone = lab.work().join(format!("refs-{}-v{v}", client.name()));
            client.run(
                lab.work(),
                [
                    "-c",
                    &version(v),
                    "clone",
                    "-q",
                    "--bare",
                    &lab.url("refs"),
                    clone.to_str().unwrap(),
                ],
            );
            let count = lab
                .git
                .run(&clone, ["for-each-ref", "refs/heads/b/", "--format=x"])
                .lines()
                .count();
            assert_eq!(count, 10_000, "{} v{v}", client.name());
        }
    }
    // One push deletes all of them.
    let delete: String = (0..10_000)
        .map(|n| format!("delete refs/heads/b/{n:05}\n"))
        .collect();
    lab.git
        .command(&local)
        .args(["update-ref", "--stdin"])
        .stdin(delete)
        .run();
    lab.git.run(
        &local,
        [
            "push",
            "-q",
            "--prune",
            &lab.url("refs"),
            "refs/heads/b/*:refs/heads/b/*",
        ],
    );
    let left = lab.ls_remote(&lab.git, "refs");
    assert_eq!(left.len(), 2, "main and HEAD remain: {}", left.len());
    lab.finish();
    lab.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ferabido_client_pushes_forces_and_deletes() {
    let Some(lab) = lab().await else { return };
    let Some(ferabido) = lab.ferabido() else { return };
    lab.repo("demo", ObjectFormat::Sha1).await;
    let local = lab.local("local", "sha1", 1);
    let one = lab.git.run(&local, ["rev-parse", "HEAD"]).trim().to_owned();
    ferabido.run(&local, ["push", "-q", &lab.url("demo"), "main"]);
    let two = lab.commit(&local, "two");
    ferabido.run(&local, ["push", "-q", &lab.url("demo"), "main"]);
    assert_eq!(
        id_of(&lab.ls_remote(&lab.git, "demo"), "refs/heads/main"),
        Some(two)
    );

    // A rewrite is refused without force and accepted with it.
    lab.git.run(&local, ["reset", "-q", "--hard", &one]);
    let three = lab.commit(&local, "three");
    ferabido
        .output(&local, ["push", &lab.url("demo"), "main"])
        .assert_failure();
    ferabido.run(&local, ["push", "-q", "--force", &lab.url("demo"), "main"]);
    assert_eq!(
        id_of(&lab.ls_remote(&lab.git, "demo"), "refs/heads/main"),
        Some(three.clone())
    );
    ferabido.run(
        &local,
        ["push", "-q", "--force-with-lease", &lab.url("demo"), "main"],
    );

    // A tag and a branch, then both deleted.
    lab.git.run(&local, ["tag", "v1"]);
    lab.git.run(&local, ["branch", "feature"]);
    ferabido.run(&local, ["push", "-q", &lab.url("demo"), "v1", "feature"]);
    let refs = lab.ls_remote(&lab.git, "demo");
    assert_eq!(id_of(&refs, "refs/heads/feature"), Some(three));
    assert!(id_of(&refs, "refs/tags/v1").is_some());
    ferabido.run(
        &local,
        ["push", "-q", &lab.url("demo"), "--delete", "feature", "v1"],
    );
    let refs = lab.ls_remote(&lab.git, "demo");
    assert!(id_of(&refs, "refs/heads/feature").is_none());
    assert!(id_of(&refs, "refs/tags/v1").is_none());
    lab.finish();
    lab.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sha256_repository_works_with_both_clients() {
    let Some(lab) = lab().await else { return };
    lab.repo("wide", ObjectFormat::Sha256).await;
    let local = lab.local("local", "sha256", 3);
    let head = lab.git.run(&local, ["rev-parse", "HEAD"]);
    assert_eq!(head.trim().len(), 64);
    lab.git.run(&local, ["push", "-q", &lab.url("wide"), "main"]);
    let refs = lab.ls_remote(&lab.git, "wide");
    assert_eq!(id_of(&refs, "refs/heads/main"), Some(head.trim().to_owned()));
    for client in lab.clients() {
        let clone = lab.work().join(format!("wide-{}", client.name()));
        client.run(
            lab.work(),
            ["clone", "-q", &lab.url("wide"), clone.to_str().unwrap()],
        );
        assert_eq!(
            client.run(&clone, ["rev-parse", "HEAD"]),
            head,
            "{}",
            client.name()
        );
        assert_eq!(
            lab.git.run(&clone, ["rev-parse", "--show-object-format"]).trim(),
            "sha256"
        );
        lab.git.run(&clone, ["fsck", "--strict"]);
        // And a commit back, with the client itself.
        std::fs::write(clone.join("more.txt"), client.name()).unwrap();
        client.run(&clone, ["add", "more.txt"]);
        client.run(&clone, ["commit", "-q", "-m", "more"]);
        client.run(
            &clone,
            [
                "push",
                "-q",
                "origin",
                &format!("HEAD:refs/heads/by-{}", client.name()),
            ],
        );
    }
    lab.finish();
    lab.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_pushes_to_different_references_all_succeed() {
    let Some(lab) = lab().await else { return };
    lab.repo("demo", ObjectFormat::Sha1).await;
    let base = lab.local("base", "sha1", 1);
    lab.git.run(&base, ["push", "-q", &lab.url("demo"), "main"]);
    let url = lab.url("demo");
    let mut running = Vec::new();
    let mut expected = Vec::new();
    for (n, client) in lab.clients().into_iter().cycle().take(12).enumerate() {
        let dir = lab.work().join(format!("p{n}"));
        lab.git
            .run(lab.work(), ["clone", "-q", &url, dir.to_str().unwrap()]);
        let id = lab.commit(&dir, &format!("p{n}"));
        expected.push((format!("refs/heads/p{n}"), id));
        running.push(
            client
                .command(&dir)
                .args(["push", "-q", &url, &format!("HEAD:refs/heads/p{n}")])
                .spawn(),
        );
    }
    for output in running.into_iter().map(|r| r.wait()) {
        output.assert_success();
    }
    let refs = lab.ls_remote(&lab.git, "demo");
    for (name, id) in expected {
        assert_eq!(id_of(&refs, &name), Some(id), "{name}");
    }
    lab.finish();
    lab.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ferabido_client_in_a_race_for_one_reference_has_one_winner() {
    let Some(lab) = lab().await else { return };
    let Some(ferabido) = lab.ferabido() else { return };
    lab.repo("demo", ObjectFormat::Sha1).await;
    let base = lab.local("base", "sha1", 1);
    lab.git.run(&base, ["push", "-q", &lab.url("demo"), "main"]);
    for round in 0..3 {
        let a = lab.work().join(format!("a{round}"));
        let b = lab.work().join(format!("b{round}"));
        for dir in [&a, &b] {
            lab.git.run(
                lab.work(),
                ["clone", "-q", &lab.url("demo"), dir.to_str().unwrap()],
            );
        }
        let ida = lab.commit(&a, &format!("from-a-{round}"));
        let idb = lab.commit(&b, &format!("from-b-{round}"));
        let target = format!("HEAD:refs/heads/race{round}");
        let url = lab.url("demo");
        let ra = ferabido.command(&a).args(["push", "-q", &url, &target]).spawn();
        let rb = lab.git.command(&b).args(["push", "-q", &url, &target]).spawn();
        let (oa, ob) = (ra.wait(), rb.wait());
        assert!(
            oa.success() != ob.success(),
            "exactly one push wins:\n{}\n{}",
            oa.stderr(),
            ob.stderr()
        );
        let winner = if oa.success() { ida } else { idb };
        assert_eq!(
            id_of(
                &lab.ls_remote(&lab.git, "demo"),
                &format!("refs/heads/race{round}")
            ),
            Some(winner)
        );
    }
    lab.finish();
    lab.server.shutdown().await;
}

// Repository settings seen from the git side (E05.6).

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_renamed_repository_answers_to_its_old_name_and_head_follows_the_default_branch() {
    let Some(lab) = lab().await else { return };
    lab.repo("old", ObjectFormat::Sha1).await;
    let local = lab.local("local", "sha1", 1);
    lab.git.run(&local, ["branch", "dev"]);
    lab.git
        .run(&local, ["push", "-q", &lab.url("old"), "main", "dev"]);
    let ctx = lab.server.services();
    let mut change = UpdateRepository::of(RepoRef::name("alice", "old"));
    change.name = Some("new".into());
    repos::update_repository(ctx, &Actor::System, change)
        .await
        .expect("rename");
    for client in lab.clients() {
        for name in ["old", "new"] {
            let clone = lab.work().join(format!("{}-{name}", client.name()));
            client.run(
                lab.work(),
                ["clone", "-q", &lab.url(name), clone.to_str().unwrap()],
            );
            assert_eq!(client.run(&clone, ["branch", "--show-current"]).trim(), "main");
        }
    }
    // A push by the old name arrives in the renamed repository.
    let id = lab.commit(&local, "more");
    lab.git.run(
        &local,
        ["push", "-q", &lab.url("old"), "main:refs/heads/from-old"],
    );
    assert_eq!(
        id_of(&lab.ls_remote(&lab.git, "new"), "refs/heads/from-old"),
        Some(id)
    );

    // `git ls-remote --symref` shows the new HEAD after the default branch changed.
    let mut change = UpdateRepository::of(RepoRef::name("alice", "new"));
    change.default_branch = Some("dev".into());
    repos::update_repository(ctx, &Actor::System, change)
        .await
        .expect("change the default branch");
    for client in lab.clients() {
        let out = client.run(lab.work(), ["ls-remote", "--symref", &lab.url("new"), "HEAD"]);
        assert!(
            out.starts_with("ref: refs/heads/dev\tHEAD\n"),
            "{}: {out}",
            client.name()
        );
        let clone = lab.work().join(format!("dev-{}", client.name()));
        client.run(
            lab.work(),
            ["clone", "-q", &lab.url("new"), clone.to_str().unwrap()],
        );
        assert_eq!(client.run(&clone, ["branch", "--show-current"]).trim(), "dev");
    }
    lab.finish();
    lab.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_archived_repository_can_be_fetched_but_not_pushed_to_and_opens_again() {
    let Some(lab) = lab().await else { return };
    lab.repo("demo", ObjectFormat::Sha1).await;
    let local = lab.local("local", "sha1", 1);
    lab.git.run(&local, ["push", "-q", &lab.url("demo"), "main"]);
    let ctx = lab.server.services();
    repos::archive_repository(ctx, &Actor::System, RepoRef::name("alice", "demo"))
        .await
        .expect("archive");
    lab.commit(&local, "later");
    let before = lab.ls_remote(&lab.git, "demo");
    for client in lab.clients() {
        client
            .output(&local, ["push", &lab.url("demo"), "main"])
            .assert_failure();
        client
            .output(&local, ["push", &lab.url("demo"), "main:refs/heads/other"])
            .assert_failure();
        let clone = lab.work().join(format!("archived-{}", client.name()));
        client.run(
            lab.work(),
            ["clone", "-q", &lab.url("demo"), clone.to_str().unwrap()],
        );
    }
    assert_eq!(lab.ls_remote(&lab.git, "demo"), before, "nothing changed");
    repos::unarchive_repository(ctx, &Actor::System, RepoRef::name("alice", "demo"))
        .await
        .expect("unarchive");
    lab.git.run(&local, ["push", "-q", &lab.url("demo"), "main"]);
    lab.finish();
    lab.server.shutdown().await;
}

// What SSH adds: keys and many sessions.

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_key_a_deleted_key_and_another_users_key_get_nothing() {
    let Some(lab) = lab().await else { return };
    lab.repo("secret", ObjectFormat::Sha1).await;
    lab.repo_with("open", ObjectFormat::Sha1, Visibility::Public)
        .await;
    let local = lab.local("local", "sha1", 1);
    lab.git.run(&local, ["push", "-q", &lab.url("secret"), "main"]);
    lab.git.run(&local, ["push", "-q", &lab.url("open"), "main"]);

    // A key nobody registered: refused before any repository is looked at (the sign-in throttle allows a
    // handful of failed connections per address, so this test makes few).
    let stranger = lab.ssh.keygen("stranger", "ed25519");
    for client in lab.clients() {
        let out = client
            .command(lab.work())
            .env("GIT_SSH_COMMAND", lab.with_key(&stranger))
            .args(["ls-remote", &lab.url("secret")])
            .output();
        out.assert_failure();
        assert!(
            out.stderr().contains("Permission denied"),
            "{}: {}",
            client.name(),
            out.stderr()
        );
    }

    // A key of another user: a private repository is "not found", like one that does not exist; a public
    // one can be read but not pushed to.
    add_key_check(&lab).await;
    lab.commit(&local, "more");
    for client in lab.clients() {
        let as_bob = lab.with_key(&lab.bob);
        for name in ["secret", "nothing"] {
            let out = client
                .command(lab.work())
                .env("GIT_SSH_COMMAND", &as_bob)
                .args(["ls-remote", &lab.url(name)])
                .output();
            out.assert_failure();
            assert!(
                out.stderr().contains("repository not found"),
                "{} {name}: {}",
                client.name(),
                out.stderr()
            );
        }
        let clone = lab.work().join(format!("open-{}", client.name()));
        client
            .command(lab.work())
            .env("GIT_SSH_COMMAND", &as_bob)
            .args(["clone", "-q", &lab.url("open"), clone.to_str().unwrap()])
            .run();
        let push = client
            .command(&local)
            .env("GIT_SSH_COMMAND", &as_bob)
            .args(["push", &lab.url("open"), "main"])
            .output();
        push.assert_failure();
        assert!(
            push.stderr().contains("do not have write access"),
            "{}: {}",
            client.name(),
            push.stderr()
        );
    }

    // A key that is deleted stops working at once.
    let temp = lab.ssh.keygen("temp", "ed25519");
    let added = ssh_keys::add_key(
        lab.server.services(),
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("alice".into())),
            title: None,
            key: temp.public.clone(),
        },
    )
    .await
    .unwrap();
    let as_temp = lab.with_key(&temp);
    lab.git
        .command(lab.work())
        .env("GIT_SSH_COMMAND", &as_temp)
        .args(["ls-remote", &lab.url("secret")])
        .run();
    ssh_keys::delete_key(lab.server.services(), &Actor::System, added.id)
        .await
        .unwrap();
    let out = lab
        .git
        .command(lab.work())
        .env("GIT_SSH_COMMAND", &as_temp)
        .args(["ls-remote", &lab.url("secret")])
        .output();
    out.assert_failure();
    assert!(out.stderr().contains("Permission denied"), "{}", out.stderr());
    lab.finish();
    lab.server.shutdown().await;
}

/// The key service answers for bob (sanity check of the lab: his key is registered and signs in).
async fn add_key_check(lab: &Lab) {
    let out = lab.ssh.run(lab.server.ssh_addr(), Some(&lab.bob), &[], &[]).await;
    assert_eq!(out.status, 0, "{out:?}");
    assert!(out.stdout.contains("Hi bob!"), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rsa_and_ecdsa_keys_clone_and_push_with_both_clients() {
    let Some(lab) = lab().await else { return };
    lab.repo("demo", ObjectFormat::Sha1).await;
    let local = lab.local("local", "sha1", 2);
    lab.git.run(&local, ["push", "-q", &lab.url("demo"), "main"]);
    for (name, kind, bits) in [
        ("rsa3072", "rsa", Some(3072)),
        ("p256", "ecdsa", Some(256)),
        ("p384", "ecdsa", Some(384)),
        ("p521", "ecdsa", Some(521)),
    ] {
        let key = lab.ssh.keygen_bits(name, kind, bits);
        add_key(&lab.server, "alice", &key).await;
        for client in lab.clients() {
            let clone = lab.work().join(format!("{name}-{}", client.name()));
            let command = lab.with_key(&key);
            client
                .command(lab.work())
                .env("GIT_SSH_COMMAND", &command)
                .args(["clone", "-q", &lab.url("demo"), clone.to_str().unwrap()])
                .run();
            std::fs::write(clone.join("by.txt"), format!("{name}-{}", client.name())).unwrap();
            client.run(&clone, ["add", "by.txt"]);
            client.run(&clone, ["commit", "-q", "-m", name]);
            client
                .command(&clone)
                .env("GIT_SSH_COMMAND", &command)
                .args([
                    "push",
                    "-q",
                    "origin",
                    &format!("HEAD:refs/heads/{name}-{}", client.name()),
                ])
                .run();
        }
    }
    let refs = lab.ls_remote(&lab.git, "demo");
    for name in ["rsa3072", "p256", "p384", "p521"] {
        for client in lab.clients() {
            assert!(
                id_of(&refs, &format!("refs/heads/{name}-{}", client.name())).is_some(),
                "{name} {}",
                client.name()
            );
        }
    }
    lab.finish();
    lab.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn thirty_two_parallel_clones_all_succeed() {
    let Some(lab) = lab().await else { return };
    lab.repo("demo", ObjectFormat::Sha1).await;
    let local = lab.local("local", "sha1", 5);
    lab.git.run(&local, ["push", "-q", &lab.url("demo"), "main"]);
    let head = lab.git.run(&local, ["rev-parse", "HEAD"]);
    let url = lab.url("demo");
    let mut running = Vec::new();
    for (n, client) in lab.clients().into_iter().cycle().take(32).enumerate() {
        let dir = lab.work().join(format!("clone{n}"));
        running.push((
            dir.clone(),
            client
                .command(lab.work())
                .args(["clone", "-q", &url, dir.to_str().unwrap()])
                .spawn(),
        ));
    }
    for (dir, run) in running {
        run.wait().assert_success();
        assert_eq!(lab.git.run(&dir, ["rev-parse", "HEAD"]), head, "{dir:?}");
    }
    // Sixteen pushes at once to sixteen references, then every one of them is there.
    let mut pushes = Vec::new();
    for (n, client) in lab.clients().into_iter().cycle().take(16).enumerate() {
        let dir = lab.work().join(format!("clone{n}"));
        lab.commit(&dir, &format!("push{n}"));
        pushes.push(
            client
                .command(&dir)
                .args(["push", "-q", "origin", &format!("HEAD:refs/heads/par{n}")])
                .spawn(),
        );
    }
    for run in pushes {
        run.wait().assert_success();
    }
    let refs = lab.ls_remote(&lab.git, "demo");
    for n in 0..16 {
        assert!(id_of(&refs, &format!("refs/heads/par{n}")).is_some(), "par{n}");
    }
    lab.finish();
    lab.server.shutdown().await;
}
