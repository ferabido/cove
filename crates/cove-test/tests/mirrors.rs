//! Import by URL, pull mirrors and push mirrors against a second server started by the harness (E18.1 to
//! E18.3): authentication, the guard against internal addresses, a cancelled import, a changing upstream with
//! a force-pushed branch, and what is never shown. No test reaches the internet.

use std::collections::BTreeMap;
use std::time::Duration;

use cove_core::code::{self, ListBranches, ListTags};
use cove_core::code_write::{
    self, CommitFiles, CreateBranch, CreateTag, DeleteBranch, ExpectedFile, FileData, FileOp,
};
use cove_core::mirrors::{self, NewPushMirror, RemoteCredentials, UpdatePullMirror, mirror_codes};
use cove_core::repos::{self, CreateRepository, ImportRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Error, PageRequest, Scopes};
use cove_test::{EventLog, TestServer};

struct Upstream {
    server: TestServer,
    token: String,
    repo: cove_core::RepoId,
}

async fn commit(
    server: &TestServer,
    repo: cove_core::RepoId,
    branch: &str,
    create: bool,
    file: &str,
    text: &str,
) {
    code_write::commit_files(
        server.services(),
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: branch.into(),
            create_branch: create,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: file.into(),
                content: FileData::Text(text.into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: format!("write {file}"),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
}

async fn user(server: &TestServer, name: &str) {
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
    .unwrap();
}

async fn token(server: &TestServer, user: &str, scopes: &str, read_only: bool) -> String {
    tokens::create_token(
        server.services(),
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name(user.into())),
            name: format!("t{}", scopes.len()),
            scopes: Scopes::parse(scopes).unwrap(),
            read_only,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .secret
    .expose()
    .to_owned()
}

/// A server with alice's private repository `proj`: `main` with two commits, `feature`, and the tag `v1`.
async fn upstream() -> Upstream {
    let server = TestServer::start().await;
    user(&server, "alice").await;
    let repo = repos::create_repository(
        server.services(),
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
    commit(&server, repo.id, "main", true, "README.md", "# proj\n").await;
    commit(&server, repo.id, "main", false, "a.txt", "a\n").await;
    code_write::create_branch(
        server.services(),
        &Actor::System,
        CreateBranch {
            repo: RepoRef::Id(repo.id),
            name: "feature".into(),
            start: None,
        },
    )
    .await
    .unwrap();
    code_write::create_tag(
        server.services(),
        &Actor::System,
        CreateTag {
            repo: RepoRef::Id(repo.id),
            name: "v1".into(),
            target: None,
            message: None,
        },
    )
    .await
    .unwrap();
    let token = token(&server, "alice", "write:repository", false).await;
    Upstream {
        server,
        token,
        repo: repo.id,
    }
}

async fn downstream(log: &EventLog) -> TestServer {
    TestServer::builder()
        .event_log(log)
        .settings(|s| {
            s.webhooks.allowed_hosts = vec!["127.0.0.1".into()];
            s.mirrors.min_interval_secs = 1;
            s.jobs.poll_interval_ms = 50;
            s.jobs.backoff_base_secs = 1;
            s.jobs.backoff_max_secs = 1;
        })
        .start()
        .await
}

fn url(up: &Upstream) -> String {
    up.server.url("/alice/proj.git")
}

fn creds(up: &Upstream) -> Option<RemoteCredentials> {
    Some(RemoteCredentials {
        username: "alice".into(),
        password: up.token.clone(),
    })
}

fn import_input(name: &str, url: String, credentials: Option<RemoteCredentials>) -> ImportRepository {
    ImportRepository {
        owner: Some(UserRef::Name("bob".into())),
        name: name.into(),
        url,
        credentials,
        description: None,
        visibility: Visibility::Private,
        mirror: false,
        mirror_interval_seconds: None,
    }
}

async fn branches(server: &TestServer, repo: cove_core::RepoId) -> BTreeMap<String, String> {
    code::list_branches(
        server.services(),
        &Actor::System,
        ListBranches {
            repo: RepoRef::Id(repo),
            query: None,
            divergence: false,
            page: PageRequest::first().with_limit(100),
        },
    )
    .await
    .unwrap()
    .items
    .into_iter()
    .map(|b| (b.name, b.commit))
    .collect()
}

async fn tags(server: &TestServer, repo: cove_core::RepoId) -> BTreeMap<String, String> {
    code::list_tags(
        server.services(),
        &Actor::System,
        ListTags {
            repo: RepoRef::Id(repo),
            query: None,
            divergence: false,
            page: PageRequest::first().with_limit(100),
        },
    )
    .await
    .unwrap()
    .items
    .into_iter()
    .map(|t| (t.name, t.commit))
    .collect()
}

async fn wait_for<F: std::future::Future<Output = bool>>(what: &str, mut check: impl FnMut() -> F) {
    for _ in 0..400 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_needs_the_login_and_copies_branches_and_tags() {
    let up = upstream().await;
    let log = EventLog::new();
    let down = downstream(&log).await;
    user(&down, "bob").await;
    let ctx = down.services();

    // Without credentials the private repository is refused, and nothing is created.
    let err = repos::import_repository(ctx, &Actor::System, import_input("copy", url(&up), None))
        .await
        .unwrap_err();
    assert_eq!(err, Error::conflict(mirror_codes::REMOTE_LOGIN_REFUSED));
    assert!(
        repos::get_repository(ctx, &Actor::System, RepoRef::Id(cove_core::RepoId::new(1)))
            .await
            .is_err()
    );
    assert!(
        !down.data_dir().join("staging").exists()
            || std::fs::read_dir(down.data_dir().join("staging"))
                .unwrap()
                .next()
                .is_none()
    );

    // A wrong password is refused the same way.
    let err = repos::import_repository(
        ctx,
        &Actor::System,
        import_input(
            "copy",
            url(&up),
            Some(RemoteCredentials {
                username: "alice".into(),
                password: "wrong".into(),
            }),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(err, Error::conflict(mirror_codes::REMOTE_LOGIN_REFUSED));

    // With the token the import works; credentials in the URL work too.
    let progress = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = progress.clone();
    let copy = repos::import_repository_with_progress(
        ctx,
        &Actor::System,
        import_input("copy", url(&up), creds(&up)),
        Some(std::sync::Arc::new(move |p: &cove_git::TransferProgress| {
            seen.lock().unwrap().push(p.task.clone());
        })),
    )
    .await
    .unwrap();
    assert!(!progress.lock().unwrap().is_empty(), "progress was reported");
    assert!(!copy.is_mirror);
    assert!(!copy.empty);
    assert_eq!(copy.default_branch, "main");
    assert_eq!(copy.visibility, Visibility::Private);
    assert_eq!(
        branches(&down, copy.id).await,
        branches(&up.server, up.repo).await
    );
    assert_eq!(tags(&down, copy.id).await, tags(&up.server, up.repo).await);
    assert!(log.of_kind("repository.created").len() == 1);
    assert!(log.of_kind("repository.pushed").len() == 1);

    // No mirror: the credentials are not kept anywhere, and the repository takes pushes.
    assert!(
        mirrors::get_pull_mirror(ctx, &Actor::System, RepoRef::Id(copy.id))
            .await
            .is_err()
    );
    commit(&down, copy.id, "main", false, "new.txt", "new\n").await;

    let in_url = url(&up).replacen("http://", &format!("http://alice:{}@", up.token), 1);
    let second = repos::import_repository(ctx, &Actor::System, import_input("copy2", in_url, None))
        .await
        .unwrap();
    assert_eq!(
        branches(&down, second.id).await,
        branches(&up.server, up.repo).await
    );

    // The name is taken; an address that is no repository is a failed transfer.
    let err = repos::import_repository(ctx, &Actor::System, import_input("copy", url(&up), creds(&up)))
        .await
        .unwrap_err();
    assert_eq!(err, Error::conflict(cove_core::codes::NAME_TAKEN));
    let err = repos::import_repository(
        ctx,
        &Actor::System,
        import_input("nothing", up.server.url("/alice/missing.git"), creds(&up)),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, Error::Conflict { code } if code.starts_with("remote_")),
        "{err:?}"
    );
    down.shutdown().await;
    up.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internal_addresses_are_refused_unless_allowed() {
    let up = upstream().await;
    let down = TestServer::start().await;
    user(&down, "bob").await;
    let err = repos::import_repository(
        down.services(),
        &Actor::System,
        import_input("copy", url(&up), creds(&up)),
    )
    .await
    .unwrap_err();
    assert_eq!(err, Error::invalid("url", mirror_codes::ADDRESS_REFUSED));
    for bad in [
        "file:///etc/passwd",
        "ftp://example.org/x.git",
        "/tmp/x",
        "http://",
        "not a url",
    ] {
        let err = repos::import_repository(
            down.services(),
            &Actor::System,
            import_input("copy", bad.into(), None),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Invalid { .. }), "{bad}: {err:?}");
    }
    // ssh needs an SSH client of the server and is not an import source anyway.
    let err = repos::import_repository(
        down.services(),
        &Actor::System,
        import_input("copy", "ssh://git@127.0.0.1/x.git".into(), None),
    )
    .await
    .unwrap_err();
    assert_eq!(err, Error::invalid("url", mirror_codes::UNSUPPORTED));
    down.shutdown().await;
    up.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_import_leaves_nothing_behind() {
    // A server that accepts and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hold = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    let log = EventLog::new();
    let down = downstream(&log).await;
    user(&down, "bob").await;
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_millis(700),
        repos::import_repository(
            down.services(),
            &Actor::System,
            import_input("copy", format!("http://127.0.0.1:{port}/x/y.git"), None),
        ),
    )
    .await;
    assert!(result.is_err(), "the import was still running when cancelled");
    assert!(started.elapsed() < Duration::from_secs(5));
    // The library call notices the cancellation; its staging directory disappears.
    let staging = down.data_dir().join("staging");
    // The blocked transfer gives up at the stall limit (15 s).
    let mut gone = false;
    for _ in 0..800 {
        if std::fs::read_dir(&staging).map_or(true, |mut d| d.next().is_none()) {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(gone, "the staging directory was not removed");
    let found = repos::list_repositories(
        down.services(),
        &Actor::System,
        Default::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert!(found.items.is_empty());
    assert!(log.of_kind("repository.created").is_empty());
    hold.abort();
    down.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pull_mirror_follows_a_changing_upstream_and_is_read_only() {
    let up = upstream().await;
    let log = EventLog::new();
    let down = downstream(&log).await;
    user(&down, "bob").await;
    let ctx = down.services();
    let mut input = import_input("mirror", url(&up), creds(&up));
    input.mirror = true;
    input.mirror_interval_seconds = Some(3600);
    let mirror = repos::import_repository(ctx, &Actor::System, input)
        .await
        .unwrap();
    assert!(mirror.is_mirror);
    let info = mirrors::get_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    assert_eq!(info.interval_seconds, 3600);
    assert!(info.has_password);
    assert_eq!(info.username, "alice");
    assert_eq!(info.remote_url, url(&up), "the URL is stored without credentials");
    assert_eq!(
        branches(&down, mirror.id).await,
        branches(&up.server, up.repo).await
    );

    // The password is sealed in the database and appears nowhere else.
    let row: (String,) = sqlx_secret(&down, mirror.id).await;
    assert!(row.0.starts_with("enc:v1:"), "{}", row.0);
    assert!(!row.0.contains(&up.token));

    // Nobody can change the content.
    let err = code_write::commit_files(
        ctx,
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(mirror.id),
            branch: "main".into(),
            create_branch: false,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "x".into(),
                content: FileData::Text("x".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "x".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await;
    // `System` is not stopped by the access check; a user is.
    drop(err);
    let bob_token = token(&down, "bob", "write:repository", false).await;
    let bob = tokens::authenticate_token(ctx, &bob_token).await.unwrap();
    let err = code_write::commit_files(
        ctx,
        &bob,
        CommitFiles {
            repo: RepoRef::Id(mirror.id),
            branch: "main".into(),
            create_branch: false,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "y".into(),
                content: FileData::Text("y".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "y".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err, Error::conflict(cove_core::codes::REPOSITORY_IS_MIRROR));

    // The upstream changes: a new commit, a new tag, a deleted branch and a branch that is rewritten.
    commit(&up.server, up.repo, "main", false, "b.txt", "b\n").await;
    code_write::create_tag(
        up.server.services(),
        &Actor::System,
        CreateTag {
            repo: RepoRef::Id(up.repo),
            name: "v2".into(),
            target: None,
            message: None,
        },
    )
    .await
    .unwrap();
    commit(&up.server, up.repo, "feature", false, "f.txt", "f\n").await;
    code_write::create_branch(
        up.server.services(),
        &Actor::System,
        CreateBranch {
            repo: RepoRef::Id(up.repo),
            name: "gone".into(),
            start: None,
        },
    )
    .await
    .unwrap();
    let before = mirrors::get_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    let queued = mirrors::sync_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    assert!(queued.queued);
    wait_for("the first synchronisation", || async {
        let now = mirrors::get_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
            .await
            .unwrap();
        now.last_synced_at > before.last_synced_at && branches(&down, mirror.id).await.contains_key("gone")
    })
    .await;
    assert_eq!(
        branches(&down, mirror.id).await,
        branches(&up.server, up.repo).await
    );
    assert_eq!(tags(&down, mirror.id).await, tags(&up.server, up.repo).await);

    // Force: `feature` is deleted and made again from an older commit with other content; `gone` is deleted.
    code_write::delete_branch(
        up.server.services(),
        &Actor::System,
        DeleteBranch {
            repo: RepoRef::Id(up.repo),
            name: "feature".into(),
            expected_tip: None,
        },
    )
    .await
    .unwrap();
    code_write::delete_branch(
        up.server.services(),
        &Actor::System,
        DeleteBranch {
            repo: RepoRef::Id(up.repo),
            name: "gone".into(),
            expected_tip: None,
        },
    )
    .await
    .unwrap();
    code_write::create_branch(
        up.server.services(),
        &Actor::System,
        CreateBranch {
            repo: RepoRef::Id(up.repo),
            name: "feature".into(),
            start: Some("v1".into()),
        },
    )
    .await
    .unwrap();
    commit(&up.server, up.repo, "feature", false, "other.txt", "rewritten\n").await;
    let mirrored_before = branches(&down, mirror.id).await;
    let at = mirrors::get_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    mirrors::sync_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    wait_for("the forced synchronisation", || async {
        let now = mirrors::get_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
            .await
            .unwrap();
        now.last_synced_at > at.last_synced_at
    })
    .await;
    let want = branches(&up.server, up.repo).await;
    assert_eq!(branches(&down, mirror.id).await, want);
    assert_ne!(
        branches(&down, mirror.id).await["feature"],
        mirrored_before["feature"]
    );
    assert!(!branches(&down, mirror.id).await.contains_key("gone"));

    // A wrong remote: the failure is recorded (without the password), the owner is told once, a fix heals.
    mirrors::update_pull_mirror(
        ctx,
        &Actor::System,
        UpdatePullMirror {
            repo: RepoRef::Id(mirror.id),
            url: None,
            credentials: Some(RemoteCredentials {
                username: "alice".into(),
                password: "wrong-password".into(),
            }),
            interval_seconds: None,
            enabled: None,
        },
    )
    .await
    .unwrap();
    mirrors::sync_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    wait_for("the failure", || async {
        mirrors::get_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
            .await
            .unwrap()
            .failures
            >= 1
    })
    .await;
    let failed = mirrors::get_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    assert_eq!(failed.state, mirrors::MirrorState::Failing);
    assert!(!failed.last_error.is_empty());
    assert!(!failed.last_error.contains("wrong-password") && !failed.last_error.contains(&up.token));
    let events = log.of_kind("repository.mirror_sync_failed");
    assert_eq!(events.len(), 1);
    assert!(!format!("{:?}", events[0].event).contains("wrong-password"));
    mirrors::update_pull_mirror(
        ctx,
        &Actor::System,
        UpdatePullMirror {
            repo: RepoRef::Id(mirror.id),
            url: None,
            credentials: creds(&up),
            interval_seconds: None,
            enabled: None,
        },
    )
    .await
    .unwrap();
    mirrors::sync_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    wait_for("the recovery", || async {
        mirrors::get_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
            .await
            .unwrap()
            .failures
            == 0
    })
    .await;

    // The schedule: an interval of one second and a tick (what `mirror.tick` runs).
    mirrors::update_pull_mirror(
        ctx,
        &Actor::System,
        UpdatePullMirror {
            repo: RepoRef::Id(mirror.id),
            url: None,
            credentials: None,
            interval_seconds: Some(1),
            enabled: None,
        },
    )
    .await
    .unwrap();
    commit(&up.server, up.repo, "main", false, "c.txt", "c\n").await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(mirrors::run_tick(ctx).await.unwrap() >= 1);
    wait_for("the scheduled synchronisation", || async {
        branches(&down, mirror.id).await == branches(&up.server, up.repo).await
    })
    .await;

    // Ending the mirroring makes it an ordinary repository.
    mirrors::detach_pull_mirror(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    let after = repos::get_repository(ctx, &Actor::System, RepoRef::Id(mirror.id))
        .await
        .unwrap();
    assert!(!after.is_mirror);
    down.shutdown().await;
    up.server.shutdown().await;
}

/// The sealed password of a pull mirror, straight from the database.
async fn sqlx_secret(server: &TestServer, repo: cove_core::RepoId) -> (String,) {
    let row = cove_store::mirrors::get_pull(server.store().reader(), repo)
        .await
        .unwrap()
        .unwrap();
    (row.secret,)
}

/// A server with an empty repository `bob/target` that accepts pushes with `token`.
async fn target() -> Upstream {
    let server = TestServer::start().await;
    user(&server, "alice").await;
    let repo = repos::create_repository(
        server.services(),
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
    let token = token(&server, "alice", "write:repository", false).await;
    Upstream {
        server,
        token,
        repo: repo.id,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_mirror_copies_after_pushes_and_on_request() {
    let target = target().await;
    let log = EventLog::new();
    let src = downstream(&log).await;
    user(&src, "bob").await;
    let ctx = src.services();
    let repo = repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("bob".into())),
            name: "source".into(),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    commit(&src, repo.id, "main", true, "README.md", "# source\n").await;
    let mirror = mirrors::add_push_mirror(
        ctx,
        &Actor::System,
        NewPushMirror {
            repo: RepoRef::Id(repo.id),
            url: target.server.url("/alice/proj.git"),
            credentials: Some(RemoteCredentials {
                username: "alice".into(),
                password: target.token.clone(),
            }),
            sync_on_push: Some(true),
            interval_seconds: None,
        },
    )
    .await
    .unwrap();
    assert!(mirror.has_password);
    assert!(mirror.public_key.is_empty(), "http remotes have no key pair");
    // On request.
    assert!(
        mirrors::sync_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), mirror.id)
            .await
            .unwrap()
            .queued
    );
    wait_for("the first push", || async {
        branches(&target.server, target.repo).await.contains_key("main")
    })
    .await;

    // After a push to the repository, a moment later.
    commit(&src, repo.id, "main", false, "more.txt", "more\n").await;
    code_write::create_tag(
        ctx,
        &Actor::System,
        CreateTag {
            repo: RepoRef::Id(repo.id),
            name: "v1".into(),
            target: None,
            message: None,
        },
    )
    .await
    .unwrap();
    wait_for("the push after the push", || async {
        branches(&target.server, target.repo).await == branches(&src, repo.id).await
            && tags(&target.server, target.repo).await == tags(&src, repo.id).await
    })
    .await;
    // A branch that is deleted here is deleted there.
    code_write::create_branch(
        ctx,
        &Actor::System,
        CreateBranch {
            repo: RepoRef::Id(repo.id),
            name: "topic".into(),
            start: None,
        },
    )
    .await
    .unwrap();
    wait_for("the new branch", || async {
        branches(&target.server, target.repo).await.contains_key("topic")
    })
    .await;
    code_write::delete_branch(
        ctx,
        &Actor::System,
        DeleteBranch {
            repo: RepoRef::Id(repo.id),
            name: "topic".into(),
            expected_tip: None,
        },
    )
    .await
    .unwrap();
    wait_for("the deleted branch", || async {
        !branches(&target.server, target.repo).await.contains_key("topic")
    })
    .await;
    wait_for("the success to be recorded", || async {
        let m = mirrors::get_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), mirror.id)
            .await
            .unwrap();
        m.last_synced_at.is_some() && m.failures == 0
    })
    .await;

    // A refused login is recorded without the password and reported once.
    let bad = mirrors::add_push_mirror(
        ctx,
        &Actor::System,
        NewPushMirror {
            repo: RepoRef::Id(repo.id),
            url: target.server.url("/alice/proj.git"),
            credentials: Some(RemoteCredentials {
                username: "alice".into(),
                password: "bad-secret".into(),
            }),
            sync_on_push: Some(false),
            interval_seconds: Some(3600),
        },
    )
    .await
    .unwrap();
    mirrors::sync_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), bad.id)
        .await
        .unwrap();
    wait_for("the failed push", || async {
        mirrors::get_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), bad.id)
            .await
            .unwrap()
            .failures
            >= 1
    })
    .await;
    let failed = mirrors::get_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), bad.id)
        .await
        .unwrap();
    assert!(!failed.last_error.contains("bad-secret"));
    assert!(
        log.of_kind("repository.mirror_sync_failed")
            .iter()
            .all(|e| !format!("{:?}", e.event).contains("bad-secret"))
    );
    assert_eq!(
        mirrors::list_push_mirrors(ctx, &Actor::System, RepoRef::Id(repo.id))
            .await
            .unwrap()
            .len(),
        2
    );
    mirrors::delete_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), bad.id)
        .await
        .unwrap();
    // An unsupported kind of address.
    let err = mirrors::add_push_mirror(
        ctx,
        &Actor::System,
        NewPushMirror {
            repo: RepoRef::Id(repo.id),
            url: "ftp://127.0.0.1/x.git".into(),
            credentials: None,
            sync_on_push: None,
            interval_seconds: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::Invalid { .. }), "{err:?}");
    src.shutdown().await;
    target.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_mirror_over_ssh_uses_its_own_key_and_remembers_the_host_key() {
    let target = target().await;
    let log = EventLog::new();
    let src = downstream(&log).await;
    user(&src, "bob").await;
    let ctx = src.services();
    let repo = repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("bob".into())),
            name: "source".into(),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    commit(&src, repo.id, "main", true, "README.md", "# source\n").await;
    let addr = target.server.ssh_addr();
    let mirror = mirrors::add_push_mirror(
        ctx,
        &Actor::System,
        NewPushMirror {
            repo: RepoRef::Id(repo.id),
            url: format!("ssh://git@127.0.0.1:{}/alice/proj.git", addr.port()),
            credentials: None,
            sync_on_push: Some(true),
            interval_seconds: None,
        },
    )
    .await
    .unwrap();
    assert!(
        mirror.public_key.starts_with("ssh-ed25519 "),
        "{}",
        mirror.public_key
    );
    assert!(mirror.host_key.is_empty());

    // Before the key is known at the remote, the push is refused and recorded.
    mirrors::sync_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), mirror.id)
        .await
        .unwrap();
    wait_for("the refused push", || async {
        mirrors::get_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), mirror.id)
            .await
            .unwrap()
            .failures
            >= 1
    })
    .await;
    let failed = mirrors::get_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), mirror.id)
        .await
        .unwrap();
    assert!(!failed.last_error.contains("PRIVATE KEY"));
    assert!(branches(&target.server, target.repo).await.is_empty());

    // The key is added at the remote (as a deploy key would be): the push works.
    cove_core::ssh_keys::add_key(
        target.server.services(),
        &Actor::System,
        cove_core::ssh_keys::AddSshKey {
            user: Some(UserRef::Name("alice".into())),
            title: None,
            key: mirror.public_key.clone(),
        },
    )
    .await
    .unwrap();
    mirrors::sync_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), mirror.id)
        .await
        .unwrap();
    wait_for("the push over ssh", || async {
        branches(&target.server, target.repo).await.contains_key("main")
    })
    .await;
    wait_for("the host key to be remembered", || async {
        !mirrors::get_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), mirror.id)
            .await
            .unwrap()
            .host_key
            .is_empty()
    })
    .await;
    let known = mirrors::get_push_mirror(ctx, &Actor::System, RepoRef::Id(repo.id), mirror.id)
        .await
        .unwrap();
    assert!(known.host_key.starts_with("SHA256:"));
    assert_eq!(known.failures, 0);
    // The private key is sealed in the database.
    let row = cove_store::mirrors::get_push(src.store().reader(), mirror.id)
        .await
        .unwrap()
        .unwrap();
    assert!(row.ssh_private_key.starts_with("enc:v1:"));

    // After a push to the repository the change is copied over ssh as well.
    commit(&src, repo.id, "main", false, "more.txt", "more\n").await;
    wait_for("the second push", || async {
        branches(&target.server, target.repo).await == branches(&src, repo.id).await
    })
    .await;
    src.shutdown().await;
    target.server.shutdown().await;
}
