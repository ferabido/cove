//! Adopting existing bare repositories (E18.4): the modes move, copy and hardlink, a tree, name clashes and
//! what is refused.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use cove_core::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use cove_core::repos::{self, AdoptMode, AdoptRepositories, CreateRepository, RepoRef, Visibility};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Error};
use cove_test::TestServer;

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dst = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dst);
        } else {
            std::fs::copy(e.path(), dst).unwrap();
        }
    }
}

/// Bare repositories in a directory outside any server: `<root>/alice/one.git`, `<root>/alice/two.git`,
/// `<root>/bob/three.git` and a directory that is no repository.
async fn sources() -> (tempfile::TempDir, PathBuf) {
    let maker = TestServer::start().await;
    let ctx = maker.services();
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "maker".into(),
            email: "m@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("tree");
    for (owner, name) in [("alice", "one"), ("alice", "two"), ("bob", "three")] {
        let repo = repos::create_repository(
            ctx,
            &Actor::System,
            CreateRepository {
                owner: Some(UserRef::Name("maker".into())),
                name: name.into(),
                visibility: Visibility::Private,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        code_write::commit_files(
            ctx,
            &Actor::System,
            CommitFiles {
                repo: RepoRef::Id(repo.id),
                branch: "trunk".into(),
                create_branch: true,
                start: None,
                expected_tip: None,
                files: vec![FileOp::Write {
                    path: "f.txt".into(),
                    content: FileData::Text(name.into()),
                    mode: None,
                    expect: ExpectedFile::Any,
                }],
                message: "m".into(),
                signoff: false,
                allow_empty: false,
            },
        )
        .await
        .unwrap();
        let src = cove_git::repo_path(maker.data_dir().join("repos"), repo.id.get());
        copy_dir(&src, &root.join(owner).join(format!("{name}.git")));
    }
    std::fs::create_dir_all(root.join("alice").join("plain-dir")).unwrap();
    maker.shutdown().await;
    (dir, root)
}

async fn forge() -> TestServer {
    let server = TestServer::start().await;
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
        .unwrap();
    }
    server
}

fn single(source: &Path, mode: AdoptMode) -> AdoptRepositories {
    AdoptRepositories {
        source: source.display().to_string(),
        tree: false,
        owner: Some(UserRef::Name("alice".into())),
        name: None,
        mode,
        visibility: Visibility::Private,
    }
}

fn inode(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().ino()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_mode_adopts_a_repository_and_treats_the_source_as_promised() {
    let (_keep, root) = sources().await;
    let server = forge().await;
    let ctx = server.services();

    // copy: the source stays, the files are other files.
    let src = root.join("alice").join("one.git");
    let report = repos::adopt_repositories(ctx, &Actor::System, single(&src, AdoptMode::Copy))
        .await
        .unwrap();
    let copied = &report.adopted[0];
    assert_eq!(copied.full_name, "alice/one");
    assert_eq!(copied.default_branch, "trunk");
    assert!(!copied.empty);
    assert!(src.join("HEAD").is_file());
    let dst = cove_git::repo_path(server.data_dir().join("repos"), copied.id.get());
    assert_ne!(inode(&dst.join("HEAD")), inode(&src.join("HEAD")));

    // hardlink: the source stays and shares the files.
    let src = root.join("alice").join("two.git");
    let report = repos::adopt_repositories(ctx, &Actor::System, single(&src, AdoptMode::Hardlink))
        .await
        .unwrap();
    let linked = &report.adopted[0];
    let dst = cove_git::repo_path(server.data_dir().join("repos"), linked.id.get());
    assert_eq!(inode(&dst.join("HEAD")), inode(&src.join("HEAD")));
    assert!(src.join("HEAD").is_file());

    // move: the source is gone; the repository works.
    let src = root.join("bob").join("three.git");
    let mut input = single(&src, AdoptMode::Move);
    input.owner = Some(UserRef::Name("bob".into()));
    let report = repos::adopt_repositories(ctx, &Actor::System, input)
        .await
        .unwrap();
    let moved = &report.adopted[0];
    assert_eq!(moved.full_name, "bob/three");
    assert!(!src.exists());
    let again = repos::get_repository(ctx, &Actor::System, RepoRef::Id(moved.id))
        .await
        .unwrap();
    assert!(!again.empty);
    code_write::commit_files(
        ctx,
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(moved.id),
            branch: "trunk".into(),
            create_branch: false,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "g.txt".into(),
                content: FileData::Text("g".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "after the move".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tree_is_adopted_with_name_clashes_and_junk_reported() {
    let (_keep, root) = sources().await;
    let server = forge().await;
    let ctx = server.services();
    // alice/one exists already.
    repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "ONE".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let report = repos::adopt_repositories(
        ctx,
        &Actor::System,
        AdoptRepositories {
            source: root.display().to_string(),
            tree: true,
            owner: None,
            name: None,
            mode: AdoptMode::Copy,
            visibility: Visibility::Public,
        },
    )
    .await
    .unwrap();
    let names: Vec<_> = report.adopted.iter().map(|r| r.full_name.as_str()).collect();
    assert_eq!(names, ["alice/two", "bob/three"]);
    assert!(report.adopted.iter().all(|r| r.visibility == Visibility::Public));
    let reasons: Vec<_> = report.skipped.iter().map(|s| s.reason.as_str()).collect();
    assert!(reasons.contains(&"the name is taken"), "{reasons:?}");
    assert!(reasons.contains(&"not a bare repository"), "{reasons:?}");
    // Nothing of the clashing source was touched.
    assert!(root.join("alice").join("one.git").join("HEAD").is_file());

    // A single repository with a taken name is a conflict.
    let err = repos::adopt_repositories(
        ctx,
        &Actor::System,
        single(&root.join("alice").join("one.git"), AdoptMode::Move),
    )
    .await
    .unwrap_err();
    assert_eq!(err, Error::conflict(cove_core::codes::NAME_TAKEN));
    assert!(
        root.join("alice").join("one.git").join("HEAD").is_file(),
        "a move that clashed left the source"
    );
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsuitable_sources_and_actors_are_refused() {
    let (_keep, root) = sources().await;
    let server = forge().await;
    let ctx = server.services();
    // Not a repository.
    let err = repos::adopt_repositories(
        ctx,
        &Actor::System,
        single(&root.join("alice").join("plain-dir"), AdoptMode::Copy),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::Invalid { .. }), "{err:?}");
    // A link inside.
    let victim = root.join("alice").join("one.git");
    std::os::unix::fs::symlink("/etc/passwd", victim.join("evil")).unwrap();
    let err = repos::adopt_repositories(ctx, &Actor::System, single(&victim, AdoptMode::Copy))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Invalid { .. }), "{err:?}");
    assert!(
        repos::list_repositories(
            ctx,
            &Actor::System,
            Default::default(),
            cove_core::PageRequest::first()
        )
        .await
        .unwrap()
        .items
        .is_empty()
    );
    // Inside the data directory.
    let inside = server.data_dir().join("repos");
    let err = repos::adopt_repositories(ctx, &Actor::System, single(&inside, AdoptMode::Copy))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Invalid { .. }), "{err:?}");
    // Not an administrator.
    let err = repos::adopt_repositories(ctx, &Actor::Anonymous, single(&victim, AdoptMode::Copy))
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Unauthenticated | Error::Forbidden),
        "{err:?}"
    );
    server.shutdown().await;
}
