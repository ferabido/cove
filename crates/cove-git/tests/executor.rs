//! The git executor and the repository cache (E06.1): parallel reads on one handle, deadlines that cancel
//! library calls, eviction of deleted repositories, the bound on calls in flight.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use cove_git::{ExecutorOptions, GitError, GitExecutor, GitRepo, repo_path};
use cove_test::GitClient;
use tokio::sync::oneshot;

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

/// A fast-import stream of `n` commits on `refs/heads/main`, each on the empty tree.
fn linear_history(n: usize) -> Vec<u8> {
    let mut stream = String::with_capacity(n * 96);
    for i in 0..n {
        let message = format!("commit {i}\n");
        let time = 1_767_225_600 + i;
        writeln!(stream, "commit refs/heads/main").unwrap();
        writeln!(stream, "committer Cove Test <test@cove.invalid> {time} +0000").unwrap();
        writeln!(stream, "data {}", message.len()).unwrap();
        stream.push_str(&message);
        stream.push('\n');
    }
    stream.into_bytes()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deadline_cancels_a_long_walk() {
    const COMMITS: usize = 100_000;
    let Some(client) = GitClient::find() else {
        return;
    };
    let work = client.env().work_dir();
    client.run(&work, ["init", "--bare", "-q", "long.git"]);
    let path = work.join("long.git");
    client
        .command(&path)
        .args(["fast-import", "--quiet"])
        .stdin(linear_history(COMMITS))
        .run();

    let git = GitExecutor::default();
    // Open the handle and walk a few commits.
    let few = git
        .with_repo(1, &path, "log", LONG, |repo, cancel| {
            let log = repo.log(
                rgit::LogOptions::new()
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

    // The whole history with a deadline far too short for it.
    let (report, walk_ended) = oneshot::channel();
    let started = Instant::now();
    let err = git
        .with_repo(1, &path, "log", Duration::from_millis(20), move |repo, cancel| {
            let mut walked = 0usize;
            let mut cancelled = false;
            for commit in repo.log(
                rgit::LogOptions::new()
                    .rev("refs/heads/main")
                    .cancel(cancel.clone()),
            )? {
                match commit {
                    Ok(_) => walked += 1,
                    Err(rgit::Error::Cancelled) => {
                        cancelled = true;
                        break;
                    }
                    Err(e) => return Err(e.into()),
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
        "the caller got the answer {elapsed:?} after the start, deadline 20 ms"
    );

    // The library call itself stopped through the token, long before the end of the history.
    let (walked, cancelled) = tokio::time::timeout(Duration::from_secs(10), walk_ended)
        .await
        .expect("the walk stops soon after the deadline")
        .expect("the walk reports how it ended");
    assert!(cancelled, "the walk ended through its Cancel token");
    assert!(walked < COMMITS, "walked {walked} of {COMMITS} commits");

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
