//! The git executor and the repository cache (E06.1): parallel reads on one handle, deadlines that cancel
//! library calls, eviction of deleted repositories, the bound on calls in flight. Unit tests, because the
//! executor's calls are private to this crate (E05.1); they start no programs: the history of the long
//! walk is written through the library.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use crate::{ExecutorOptions, GitError, GitExecutor, GitRepo, repo_path};

const LONG: Duration = Duration::from_secs(60);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_hundred_parallel_reads_share_one_cached_handle() {
    let dir = tempfile::tempdir().unwrap();
    let path = repo_path(dir.path(), 1);
    let repo = GitRepo::init_bare(&path).unwrap();
    let content = b"read me in parallel\n".to_vec();
    let blob = repo.write_blob(&content).unwrap();
    repo.set_reference("refs/tags/v1", blob).unwrap();
    repo.set_reference("refs/tags/v2", blob).unwrap();
    drop(repo);

    let git = GitExecutor::new(ExecutorOptions::new().max_in_flight(8));
    let tasks: Vec<_> = (0..200)
        .map(|_| {
            let git = git.clone();
            let path = path.clone();
            tokio::spawn(async move {
                git.with_repo(1, path, "read", LONG, |repo, _cancel| {
                    let id = repo.rev_parse("refs/tags/v1")?;
                    let data = repo.find_blob(&id)?.data().to_vec();
                    let refs = repo.references("refs/")?.count();
                    Ok((std::ptr::from_ref(repo).addr(), data, refs))
                })
                .await
            })
        })
        .collect();

    let mut handles = std::collections::BTreeSet::new();
    for task in tasks {
        let (handle, data, refs) = task.await.unwrap().unwrap();
        assert_eq!(data, content);
        assert_eq!(refs, 2);
        handles.insert(handle);
    }
    assert_eq!(handles.len(), 1, "every read used the same handle");

    let stats = git.stats();
    assert_eq!(stats.calls, 200);
    assert_eq!(stats.cache.misses, 1, "the repository was opened once");
    assert_eq!(stats.cache.hits, 199);
    assert_eq!(stats.cache.entries, 1);
    assert!(stats.peak_in_flight <= 8, "{stats:?}");
    assert_eq!(stats.in_flight, 0);
    assert_eq!(stats.deadline_exceeded, 0);
}

/// A repository with a work tree at `path` and `n` commits on `main`, each on the empty tree, written
/// through the library (no git program in unit tests).
fn linear_history(path: &std::path::Path, n: usize) {
    let repo = ferabido::Repository::init(
        path,
        ferabido::InitOptions::new()
            .initial_branch("main")
            .open_options(ferabido::OpenOptions::isolated()),
    )
    .unwrap();
    for i in 0..n {
        let time = ferabido::Time {
            seconds: 1_767_225_600 + i64::try_from(i).unwrap(),
            offset_minutes: 0,
        };
        let me = ferabido::Signature::new("Cove Test", "test@cove.invalid").with_time(time);
        repo.commit(
            ferabido::CommitOptions::new()
                .message(format!("commit {i}"))
                .allow_empty(true)
                .author(me.clone())
                .committer(me),
        )
        .unwrap();
    }
}

/// A walk that is still running when its deadline passes: the job reads one commit, then waits until
/// the executor cancels its token at the deadline and reads on. The library call stops at its next
/// check with `Cancelled`, the caller has `DeadlineExceeded` on time, the permit comes back. (Before
/// E05.1 this walked a 100,000-commit history made by `git fast-import`; unit tests start no programs,
/// and waiting for the token makes the test independent of the machine's speed.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deadline_cancels_a_running_walk() {
    const COMMITS: usize = 20;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("walk");
    linear_history(&path, COMMITS);

    let git = GitExecutor::default();
    // Open the handle and walk a few commits.
    let few = git
        .with_repo(1, &path, "log", LONG, |repo, cancel| {
            let log = repo.log(
                ferabido::LogOptions::new()
                    .rev("refs/heads/main")
                    .max_count(5)
                    .cancel(cancel.clone()),
            )?;
            let commits = log.collect::<Result<Vec<_>, _>>()?;
            Ok(commits
                .iter()
                .map(|c| c.summary().to_string())
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    let last = COMMITS - 1;
    assert_eq!(few.first().map(String::as_str), Some(&*format!("commit {last}")));
    assert_eq!(few.len(), 5);

    // The whole history with a deadline that passes while the walk runs.
    let (report, walk_ended) = oneshot::channel();
    let started = Instant::now();
    let err = git
        .with_repo(1, &path, "log", Duration::from_millis(50), move |repo, cancel| {
            let mut walked = 0usize;
            let mut cancelled = false;
            for commit in repo.log(
                ferabido::LogOptions::new()
                    .rev("refs/heads/main")
                    .cancel(cancel.clone()),
            )? {
                match commit {
                    Ok(_) => walked += 1,
                    Err(ferabido::Error::Cancelled) => {
                        cancelled = true;
                        break;
                    }
                    Err(e) => return Err(e.into()),
                }
                if walked == 1 {
                    let waiting = Instant::now();
                    while !cancel.is_cancelled() && waiting.elapsed() < Duration::from_secs(10) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            }
            let _ = report.send((walked, cancelled));
            if cancelled {
                Err(GitError::Cancelled)
            } else {
                Ok(walked)
            }
        })
        .await
        .unwrap_err();
    let elapsed = started.elapsed();
    assert!(matches!(err, GitError::DeadlineExceeded), "{err}");
    assert!(
        elapsed < Duration::from_secs(2),
        "the caller got the answer {elapsed:?} after the start, deadline 50 ms"
    );

    // The library call itself stopped through the token, right after the deadline.
    let (walked, cancelled) = tokio::time::timeout(Duration::from_secs(10), walk_ended)
        .await
        .expect("the walk stops soon after the deadline")
        .expect("the walk reports how it ended");
    assert!(cancelled, "the walk ended through its Cancel token");
    assert_eq!(walked, 1, "no commit was read after the deadline");

    // Its permit is back and the executor serves the next call.
    let deadline = Instant::now() + Duration::from_secs(10);
    while git.stats().in_flight > 0 {
        assert!(Instant::now() < deadline, "the cancelled call still runs");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let head = git
        .with_repo(1, &path, "head", LONG, |repo, _cancel| {
            Ok(repo.rev_parse("refs/heads/main")?.to_hex())
        })
        .await
        .unwrap();
    assert_eq!(head.len(), 40);
    let stats = git.stats();
    assert_eq!(stats.deadline_exceeded, 1);
    assert_eq!(stats.cache.misses, 1, "one handle for all three calls");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_repository_is_evicted() {
    let dir = tempfile::tempdir().unwrap();
    let path = repo_path(dir.path(), 5);
    let repo = GitRepo::init_bare(&path).unwrap();
    let blob = repo.write_blob(b"old\n").unwrap();
    repo.set_reference("refs/tags/old", blob).unwrap();
    drop(repo);

    let git = GitExecutor::default();
    let refs = |git: GitExecutor, path: std::path::PathBuf| async move {
        git.with_repo(5, path, "refs", LONG, |repo, _cancel| {
            Ok(repo
                .references("refs/")?
                .map(|r| r.name.to_string())
                .collect::<Vec<_>>())
        })
        .await
    };
    assert_eq!(refs(git.clone(), path.clone()).await.unwrap(), ["refs/tags/old"]);
    assert!(git.cache().contains(5));

    // The repository service deletes: evict, then remove the directory.
    assert!(git.evict(5));
    std::fs::remove_dir_all(&path).unwrap();
    let err = refs(git.clone(), path.clone()).await.unwrap_err();
    assert!(matches!(err, GitError::NotFound), "{err}");
    assert!(!git.cache().contains(5), "a failed open is not cached");

    // A new repository in the same place is read fresh, not through the old handle.
    let repo = GitRepo::init_bare(&path).unwrap();
    let blob = repo.write_blob(b"new\n").unwrap();
    repo.set_reference("refs/tags/new", blob).unwrap();
    drop(repo);
    assert_eq!(refs(git.clone(), path.clone()).await.unwrap(), ["refs/tags/new"]);

    let stats = git.stats().cache;
    assert_eq!((stats.misses, stats.hits, stats.evictions), (3, 0, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_more_calls_in_flight_than_permits() {
    const PERMITS: usize = 3;
    let git = GitExecutor::new(ExecutorOptions::new().max_in_flight(PERMITS));
    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let tasks: Vec<_> = (0..32)
        .map(|_| {
            let git = git.clone();
            let running = Arc::clone(&running);
            let peak = Arc::clone(&peak);
            tokio::spawn(async move {
                git.run("sleep", LONG, move |_cancel| {
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    running.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
                .await
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    let peak = peak.load(Ordering::SeqCst);
    assert!(peak <= PERMITS, "{peak} calls ran at once, {PERMITS} permits");
    assert!(peak >= 2, "the calls did run in parallel ({peak})");
    let stats = git.stats();
    assert!(stats.peak_in_flight <= PERMITS, "{stats:?}");
    assert_eq!(stats.max_in_flight, PERMITS);
    assert!(stats.permit_waits > 0, "{stats:?}");
    assert_eq!(stats.in_flight, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_for_a_permit_counts_against_the_deadline() {
    let git = GitExecutor::new(ExecutorOptions::new().max_in_flight(1));
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (holding, held) = oneshot::channel();
    let holder = {
        let git = git.clone();
        tokio::spawn(async move {
            git.run("hold", LONG, move |_cancel| {
                let _ = holding.send(());
                let _ = released.recv_timeout(Duration::from_secs(30));
                Ok(())
            })
            .await
        })
    };
    held.await.unwrap();

    let started = Instant::now();
    let err = git
        .run(
            "queued",
            Duration::from_millis(50),
            |_cancel| -> Result<(), GitError> { panic!("ran without a permit") },
        )
        .await
        .unwrap_err();
    let elapsed = started.elapsed();
    assert!(matches!(err, GitError::DeadlineExceeded), "{err}");
    assert!(elapsed >= Duration::from_millis(40), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");

    release.send(()).unwrap();
    holder.await.unwrap().unwrap();
    let stats = git.stats();
    assert_eq!((stats.permit_waits, stats.deadline_exceeded), (1, 1));
    // The permit is free again.
    assert_eq!(git.run("after", LONG, |_cancel| Ok(7)).await.unwrap(), 7);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_call_cancels_the_library_call() {
    let git = GitExecutor::default();
    let (started_tx, started) = oneshot::channel();
    let (seen_tx, seen) = oneshot::channel();
    let call = git.run("spin", LONG, move |cancel| -> Result<(), GitError> {
        let _ = started_tx.send(());
        let begin = Instant::now();
        while !cancel.is_cancelled() && begin.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = seen_tx.send(cancel.is_cancelled());
        Err(GitError::Cancelled)
    });
    // The client goes away once the call runs: the call's future is dropped.
    tokio::select! {
        _ = call => panic!("the call ended on its own"),
        _ = started => {}
    }
    let cancelled = tokio::time::timeout(Duration::from_secs(10), seen)
        .await
        .expect("the job ends soon after the drop")
        .unwrap();
    assert!(cancelled, "the job saw its token cancelled");
    assert_eq!(git.stats().abandoned, 1);
}

// ---------------------------------------------------------------------------------------------------
// The typed operations of `RepoStorage` (E05.1).

mod storage {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::{LONG, linear_history};
    use crate::{GitError, GitExecutor, InitRepository, ObjectFormat, PurgeReport, RepoStorage, repo_path};

    fn storage(dir: &std::path::Path) -> RepoStorage {
        RepoStorage::new(GitExecutor::default(), dir.join("repos"), dir.join("trash"))
    }

    fn init(format: ObjectFormat, branch: &str) -> InitRepository {
        InitRepository {
            object_format: format,
            default_branch: branch.to_owned(),
        }
    }

    fn at(millis: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(millis)
    }

    fn trash_names(storage: &RepoStorage) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(storage.trash_dir())
            .map(|entries| {
                entries
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[tokio::test]
    async fn init_creates_an_empty_bare_repository_at_the_place_of_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage(dir.path());
        storage
            .init(300, init(ObjectFormat::Sha1, "main"), LONG)
            .await
            .unwrap();
        let path = repo_path(storage.repos_dir(), 300);
        assert_eq!(path, dir.path().join("repos/2c/300.git"));
        assert!(path.join("objects").is_dir(), "bare: objects/ in the root");
        assert!(!path.join(".git").exists());
        assert!(storage.exists(300));
        assert!(!storage.exists(301));

        let facts = storage.facts(300, LONG).await.unwrap();
        assert!(facts.empty);
        assert_eq!(facts.head_branch.as_deref(), Some("main"));
        assert_eq!(facts.size_bytes, 0);
        assert_eq!(facts.object_format, ObjectFormat::Sha1);

        storage
            .init(7, init(ObjectFormat::Sha256, "trunk"), LONG)
            .await
            .unwrap();
        let facts = storage.facts(7, LONG).await.unwrap();
        assert_eq!(facts.object_format, ObjectFormat::Sha256);
        assert_eq!(facts.head_branch.as_deref(), Some("trunk"));

        let missing = storage.facts(8, LONG).await.unwrap_err();
        assert!(matches!(missing, GitError::NotFound), "{missing}");
    }

    #[tokio::test]
    async fn init_moves_a_leftover_directory_to_the_trash() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage(dir.path());
        let path = repo_path(storage.repos_dir(), 5);
        std::fs::create_dir_all(path.join("objects")).unwrap();
        std::fs::write(path.join("stale"), "from a creation that never committed").unwrap();

        storage
            .init(5, init(ObjectFormat::Sha1, "main"), LONG)
            .await
            .unwrap();
        assert!(
            !path.join("stale").exists(),
            "the new repository does not adopt old content"
        );
        let names = trash_names(&storage);
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].ends_with("-5.git"), "{names:?}");
        assert!(storage.trash_dir().join(&names[0]).join("stale").is_file());
    }

    #[tokio::test]
    async fn the_default_branch_of_an_empty_repository_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage(dir.path());
        storage
            .init(1, init(ObjectFormat::Sha1, "main"), LONG)
            .await
            .unwrap();
        storage.set_default_branch(1, "develop", LONG).await.unwrap();
        let facts = storage.facts(1, LONG).await.unwrap();
        assert_eq!(facts.head_branch.as_deref(), Some("develop"));
        assert!(facts.empty);

        let invalid = storage.set_default_branch(1, "a..b", LONG).await.unwrap_err();
        assert!(matches!(invalid, GitError::Reference(_)), "{invalid}");
    }

    #[tokio::test]
    async fn the_default_branch_of_a_repository_with_commits_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage(dir.path());
        // A repository with history at the place of id 3 (a work tree repository is fine for the facts).
        linear_history(&repo_path(storage.repos_dir(), 3), 3);
        let facts = storage.facts(3, LONG).await.unwrap();
        assert!(!facts.empty);
        assert!(facts.size_bytes > 0, "{facts:?}");
        assert_eq!(facts.head_branch.as_deref(), Some("main"));

        let missing = storage.set_default_branch(3, "nope", LONG).await.unwrap_err();
        assert!(matches!(missing, GitError::NoSuchBranch), "{missing}");
        storage.set_default_branch(3, "main", LONG).await.unwrap();
    }

    #[tokio::test]
    async fn trash_restore_and_purge() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage(dir.path());
        for id in [1, 2] {
            storage
                .init(id, init(ObjectFormat::Sha1, "main"), LONG)
                .await
                .unwrap();
        }
        storage.facts(1, LONG).await.unwrap();
        assert!(storage.executor().cache().contains(1));

        // Deleted at 1000 ms and 2000 ms after the epoch.
        let first = storage.trash(1, at(1000), LONG).await.unwrap().unwrap();
        assert_eq!(first.name(), "1000-1.git");
        assert!(!storage.exists(1));
        assert!(
            !storage.executor().cache().contains(1),
            "trashing evicts the handle"
        );
        let missing = storage.facts(1, LONG).await.unwrap_err();
        assert!(matches!(missing, GitError::NotFound), "{missing}");
        storage.trash(2, at(2000), LONG).await.unwrap().unwrap();
        assert_eq!(
            storage.trash(2, at(3000), LONG).await.unwrap(),
            None,
            "nothing left to trash"
        );

        // A deletion that did not commit is undone.
        storage.restore(1, first, LONG).await.unwrap();
        assert!(storage.exists(1));
        assert!(storage.facts(1, LONG).await.unwrap().empty);
        let again = storage.trash(1, at(1000), LONG).await.unwrap().unwrap();

        // An entry the server did not name is left alone.
        std::fs::write(storage.trash_dir().join("notes.txt"), "kept").unwrap();
        assert_eq!(trash_names(&storage), ["1000-1.git", "2000-2.git", "notes.txt"]);

        // Strictly before the cut-off goes.
        let report = storage.purge_trash(at(1000), LONG).await.unwrap();
        assert_eq!((report.removed, report.kept, report.failed), (0, 3, 0));
        let report = storage.purge_trash(at(1001), LONG).await.unwrap();
        assert_eq!((report.removed, report.kept, report.failed), (1, 2, 0));
        assert_eq!(trash_names(&storage), ["2000-2.git", "notes.txt"]);
        let restored = storage.restore(1, again, LONG).await.unwrap_err();
        assert!(matches!(restored, GitError::Library(_)), "{restored}");

        let report = storage.purge_trash(SystemTime::now(), LONG).await.unwrap();
        assert_eq!(
            report,
            PurgeReport {
                removed: 1,
                kept: 1,
                failed: 0
            }
        );
        assert_eq!(trash_names(&storage), ["notes.txt"]);
    }

    #[tokio::test]
    async fn the_same_id_trashed_twice_at_once_gets_two_entries() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage(dir.path());
        for _ in 0..2 {
            storage
                .init(9, init(ObjectFormat::Sha1, "main"), LONG)
                .await
                .unwrap();
            storage.trash(9, at(5000), LONG).await.unwrap().unwrap();
        }
        assert_eq!(trash_names(&storage), ["5000-9-1.git", "5000-9.git"]);
        let report = storage.purge_trash(at(5001), LONG).await.unwrap();
        assert_eq!(report.removed, 2);
    }

    #[tokio::test]
    async fn purging_a_missing_trash_directory_finds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage(dir.path());
        let report = storage.purge_trash(SystemTime::now(), LONG).await.unwrap();
        assert_eq!(report, PurgeReport::default());
    }
}
