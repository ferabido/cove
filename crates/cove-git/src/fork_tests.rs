//! Forks and pools (E05.15, E05.16): unit tests through the library only (no git program).

use std::path::Path;
use std::time::Duration;

use crate::{ExecutorOptions, FastForward, GitExecutor, InitRepository, ObjectFormat, RepoStorage};

const LONG: Duration = Duration::from_secs(60);

fn storage(dir: &Path) -> RepoStorage {
    RepoStorage::new(
        GitExecutor::new(ExecutorOptions::new()),
        dir.join("repos"),
        dir.join("trash"),
    )
}

fn me(i: i64) -> ferabido::Signature {
    ferabido::Signature::new("Cove Test", "test@cove.invalid").with_time(ferabido::Time {
        seconds: 1_767_225_600 + i,
        offset_minutes: 0,
    })
}

/// Adds a commit with one blob of `size` bytes on `branch` of the bare repository at `path`.
fn commit(path: &Path, branch: &str, name: &str, size: usize, at: i64) -> String {
    let repo = ferabido::OpenOptions::isolated().open(path).unwrap();
    let mut data = Vec::with_capacity(size);
    let mut x = u64::try_from(at).unwrap() + 12345;
    while data.len() < size {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        data.extend_from_slice(&x.to_le_bytes());
    }
    let blob = repo.write_blob(&data).unwrap();
    let full = format!("refs/heads/{branch}");
    let parent = repo.find_reference(&full).unwrap().and_then(|r| r.id);
    let base = parent.map(|p| repo.find_commit(&p).unwrap().tree);
    let mut editor = repo.tree_editor(base.as_ref()).unwrap();
    editor.set(name, ferabido::EntryMode::BLOB, blob).unwrap();
    let tree = editor.write().unwrap();
    let commit = repo
        .commit_tree(ferabido::NewCommit::new(tree, me(at), me(at), format!("commit {at}\n")).parents(parent))
        .unwrap();
    repo.transaction()
        .update(&full, commit, ferabido::Expected::Any)
        .commit()
        .unwrap();
    commit.to_hex()
}

async fn init(storage: &RepoStorage, id: i64) {
    storage
        .init(
            id,
            InitRepository {
                object_format: ObjectFormat::Sha1,
                default_branch: "main".to_owned(),
            },
            LONG,
        )
        .await
        .unwrap();
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0;
    for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
        let meta = entry.metadata().unwrap();
        total += if meta.is_dir() {
            dir_size(&entry.path())
        } else {
            meta.len()
        };
    }
    total
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_borrows_its_objects_from_the_pool() {
    let dir = tempfile::tempdir().unwrap();
    let s = storage(dir.path());
    init(&s, 1).await;
    let tip = commit(&s.path(1.into()), "main", "big.bin", 4_000_000, 1);

    s.create_fork(1, 1, 1, 2, LONG).await.unwrap();
    assert!(s.pool_exists(1));
    assert!(s.pool_size(1, LONG).await.unwrap() > 3_000_000);
    // The fork has the branch and reads the object, but stores (almost) nothing itself.
    let fork_dir = s.path(2.into());
    assert!(
        dir_size(&fork_dir.join("objects")) < 20_000,
        "{}",
        dir_size(&fork_dir.join("objects"))
    );
    let alternates = std::fs::read_to_string(fork_dir.join("objects/info/alternates")).unwrap();
    assert!(alternates.contains("pools"), "{alternates}");
    let rev = s.resolve_revision(2, "refs/heads/main", LONG).await.unwrap();
    assert_eq!(rev.commit.to_hex(), tip);
    assert!(
        std::fs::read_to_string(fork_dir.join("config"))
            .map(|c| !c.contains("origin"))
            .unwrap()
    );

    // A second fork of the fork: the pool takes the fork's new work in; the grandchild is as small.
    let tip2 = commit(&fork_dir, "main", "more.bin", 50_000, 2);
    s.create_fork(1, 2, 2, 3, LONG).await.unwrap();
    let grand = s.path(3.into());
    assert_eq!(
        s.resolve_revision(3, "refs/heads/main", LONG)
            .await
            .unwrap()
            .commit
            .to_hex(),
        tip2
    );
    assert!(
        dir_size(&grand.join("objects")) < 20_000,
        "{}",
        dir_size(&grand.join("objects"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn garbage_collection_in_a_member_loses_nothing_of_another() {
    let dir = tempfile::tempdir().unwrap();
    let s = storage(dir.path());
    init(&s, 1).await;
    let tip = commit(&s.path(1.into()), "main", "a.bin", 200_000, 1);
    s.create_fork(1, 1, 1, 2, LONG).await.unwrap();

    // The parent is deleted and garbage-collected away; the fork still reads everything.
    s.trash(1, std::time::SystemTime::now(), LONG).await.unwrap();
    std::fs::remove_dir_all(s.trash_dir()).unwrap();
    let rev = s.resolve_revision(2, "refs/heads/main", LONG).await.unwrap();
    assert_eq!(rev.commit.to_hex(), tip);
    let fork = s.path(2.into());
    let repo = ferabido::OpenOptions::isolated().open(&fork).unwrap();
    // A gc and prune of the fork (everything unreachable goes at once) keeps what the fork needs.
    repo.gc(&ferabido::GcOptions::new().prune_before(std::time::SystemTime::now() + Duration::from_secs(10)))
        .unwrap();
    let fsck = repo.fsck(&ferabido::FsckOptions::new()).unwrap();
    assert!(fsck.is_ok(), "{fsck:?}");
    let blob = repo.rev_parse("refs/heads/main:a.bin").unwrap();
    assert_eq!(repo.find_blob(&blob).unwrap().data().len(), 200_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fast_forward_from_the_parent() {
    let dir = tempfile::tempdir().unwrap();
    let s = storage(dir.path());
    init(&s, 1).await;
    let first = commit(&s.path(1.into()), "main", "a", 100, 1);
    s.create_fork(1, 1, 1, 2, LONG).await.unwrap();

    // Up to date.
    match s.fast_forward_from(2, 1, "main", LONG).await.unwrap() {
        FastForward::UpToDate { tip } => assert_eq!(tip.to_hex(), first),
        other => panic!("{other:?}"),
    }
    // The parent moves on: fast-forward, objects arrive.
    let second = commit(&s.path(1.into()), "main", "b", 100, 2);
    match s.fast_forward_from(2, 1, "main", LONG).await.unwrap() {
        FastForward::Moved { old, new, commits } => {
            assert_eq!(old.unwrap().to_hex(), first);
            assert_eq!(new.to_hex(), second);
            assert_eq!(commits, 1);
        }
        other => panic!("{other:?}"),
    }
    // Both move: diverged, nothing changes.
    commit(&s.path(1.into()), "main", "c", 100, 3);
    let mine = commit(&s.path(2.into()), "main", "d", 100, 4);
    match s.fast_forward_from(2, 1, "main", LONG).await.unwrap() {
        FastForward::Diverged { ahead, behind } => assert_eq!((ahead, behind), (1, 1)),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        s.resolve_revision(2, "refs/heads/main", LONG)
            .await
            .unwrap()
            .commit
            .to_hex(),
        mine
    );
    // A branch the parent lacks.
    assert!(matches!(
        s.fast_forward_from(2, 1, "nope", LONG).await,
        Err(crate::GitError::NoSuchBranch)
    ));
    // A new branch of the parent is created in the fork.
    commit(&s.path(1.into()), "topic", "e", 100, 5);
    assert!(matches!(
        s.fast_forward_from(2, 1, "topic", LONG).await.unwrap(),
        FastForward::Moved { old: None, .. }
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn importing_a_branch_brings_the_objects_without_a_reference() {
    let dir = tempfile::tempdir().unwrap();
    let s = storage(dir.path());
    init(&s, 1).await;
    commit(&s.path(1.into()), "main", "a", 100, 1);
    s.create_fork(1, 1, 1, 2, LONG).await.unwrap();
    let work = commit(&s.path(2.into()), "feature", "f.bin", 300_000, 2);

    assert_eq!(
        s.import_branch(1, 2, "feature", LONG)
            .await
            .unwrap()
            .unwrap()
            .to_hex(),
        work
    );
    assert!(s.import_branch(1, 2, "missing", LONG).await.unwrap().is_none());
    let repo = ferabido::OpenOptions::isolated().open(s.path(1.into())).unwrap();
    assert!(repo.find_reference("refs/heads/feature").unwrap().is_none());
    let id = ferabido::ObjectId::from_hex(repo.object_format(), work.as_bytes()).unwrap();
    assert!(repo.find_commit(&id).is_ok());
    let names: Vec<String> = repo
        .references("refs/")
        .unwrap()
        .map(|r| r.name.to_string())
        .collect();
    assert_eq!(names, vec!["refs/heads/main".to_owned()], "{names:?}");
}
