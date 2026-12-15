//! The last-commit cache (E07.6): hits, reuse of unchanged directories, the size cap, the job that
//! completes a partial map, and the rows going with their repository.

use std::time::Duration;

use cove_store::last_commits as rows;

use super::repos::{Fixture, user};
use crate::jobs::{self, JobQuery};
use crate::last_commits::{self, LastCommitPolicy, LastCommitSource, last_commits_for_dir};
use crate::repos::{self, RepoRef, Visibility};
use crate::{Actor, Error, PageRequest, RepoId, codes};

/// Three commits: `c1` writes `README`, `a/x`, `a/y`, `b/z`; `c2` changes `a/x`; `c3` changes `b/z`
/// (directory `a` is the same in `c2` and `c3`).
struct History {
    repo: RepoId,
    c1: String,
    c2: String,
    c3: String,
}

async fn history(f: &Fixture) -> History {
    let repo = f.create(f.alice, "demo", Visibility::Public).await.id;
    let git = f.storage();
    let id = repo.get();
    let c1 = git
        .test_commit(
            id,
            None,
            &[
                ("README", Some("hi")),
                ("a/x", Some("1")),
                ("a/y", Some("1")),
                ("b/z", Some("1")),
            ],
            1_000,
            "one",
        )
        .await
        .unwrap();
    let c2 = git
        .test_commit(id, Some(&c1), &[("a/x", Some("2"))], 2_000, "two")
        .await
        .unwrap();
    let c3 = git
        .test_commit(id, Some(&c2), &[("b/z", Some("2"))], 3_000, "three")
        .await
        .unwrap();
    History { repo, c1, c2, c3 }
}

fn generous(f: &Fixture) {
    f.ctx().set_last_commit_policy(LastCommitPolicy {
        cache_bytes: 1 << 30,
        quick_budget: Duration::from_secs(60),
        job_budget: Duration::from_secs(60),
    });
}

async fn rows_of(f: &Fixture) -> i64 {
    rows::count(f.ctx().store().reader(), None).await.unwrap()
}

#[tokio::test]
async fn a_second_call_is_served_from_the_cache_without_a_library_call() {
    let f = Fixture::new().await;
    generous(&f);
    let h = history(&f).await;

    let first = last_commits_for_dir(f.ctx(), h.repo, &h.c3, "").await.unwrap();
    assert_eq!(first.source, LastCommitSource::Computed);
    assert!(first.complete && !first.job_queued);
    assert_eq!(first.get("README"), Some(h.c1.as_str()));
    assert_eq!(first.get("a"), Some(h.c2.as_str()));
    assert_eq!(first.get("b"), Some(h.c3.as_str()));
    assert_eq!(rows_of(&f).await, 1);

    let calls = f.storage().executor().stats().calls;
    let second = last_commits_for_dir(f.ctx(), h.repo, &h.c3, "/").await.unwrap();
    assert_eq!(second.source, LastCommitSource::Cache);
    assert_eq!(second.entries, first.entries);
    assert_eq!(
        f.storage().executor().stats().calls,
        calls,
        "a hit makes no library call"
    );
    let stats = f.ctx().last_commit_stats();
    assert_eq!((stats.hits, stats.computed), (1, 1));

    // Another directory is another entry.
    let a = last_commits_for_dir(f.ctx(), h.repo, &h.c3, "a/").await.unwrap();
    assert_eq!(a.dir, "a");
    assert_eq!(a.get("x"), Some(h.c2.as_str()));
    assert_eq!(a.get("y"), Some(h.c1.as_str()));
    assert_eq!(rows_of(&f).await, 2);
}

#[tokio::test]
async fn a_new_commit_reuses_the_entries_of_an_unchanged_directory() {
    let f = Fixture::new().await;
    generous(&f);
    let h = history(&f).await;

    let before = last_commits_for_dir(f.ctx(), h.repo, &h.c2, "a").await.unwrap();
    assert_eq!(before.source, LastCommitSource::Computed);

    // `a` is the same tree in c3: the map is copied, with the cheap tree reads only (one library call).
    let calls = f.storage().executor().stats().calls;
    let after = last_commits_for_dir(f.ctx(), h.repo, &h.c3, "a").await.unwrap();
    assert_eq!(after.source, LastCommitSource::Reused);
    assert_eq!(after.entries, before.entries);
    assert_eq!(f.storage().executor().stats().calls - calls, 1);
    assert_eq!(f.ctx().last_commit_stats().reused, 1);
    // Now c3 has its own row: a hit.
    let again = last_commits_for_dir(f.ctx(), h.repo, &h.c3, "a").await.unwrap();
    assert_eq!(again.source, LastCommitSource::Cache);

    // `b` changed in c3: nothing to reuse, and the answer differs from the parent's.
    let b2 = last_commits_for_dir(f.ctx(), h.repo, &h.c2, "b").await.unwrap();
    let b3 = last_commits_for_dir(f.ctx(), h.repo, &h.c3, "b").await.unwrap();
    assert_eq!(b3.source, LastCommitSource::Computed);
    assert_eq!(b2.get("z"), Some(h.c1.as_str()));
    assert_eq!(b3.get("z"), Some(h.c3.as_str()));
}

#[tokio::test]
async fn the_least_recently_used_maps_go_when_the_cache_is_over_its_cap() {
    let f = Fixture::new().await;
    generous(&f);
    let h = history(&f).await;
    let ctx = f.ctx();
    let step = Duration::from_secs(1);

    for dir in ["", "a", "b"] {
        last_commits_for_dir(ctx, h.repo, &h.c3, dir).await.unwrap();
        f.t.clock.advance(step);
    }
    // Use the root map after the others, long enough later that the hit refreshes its time.
    f.t.clock.advance(Duration::from_secs(3600));
    let hit = last_commits_for_dir(ctx, h.repo, &h.c3, "").await.unwrap();
    assert_eq!(hit.source, LastCommitSource::Cache);
    f.t.clock.advance(step);

    // Shrink the cap to what is stored: the next map pushes the oldest unused one (`a`) out.
    let total = rows::total_size(ctx.store().reader()).await.unwrap();
    ctx.set_last_commit_policy(LastCommitPolicy {
        cache_bytes: u64::try_from(total).unwrap(),
        ..ctx.last_commit_policy()
    });
    last_commits_for_dir(ctx, h.repo, &h.c2, "a").await.unwrap();

    let cached = |dir: &'static str, commit: String| {
        let reader = ctx.store().reader();
        async move { rows::get(reader, h.repo, &commit, dir).await.unwrap().is_some() }
    };
    assert!(cached("", h.c3.clone()).await, "the root map was used last");
    assert!(!cached("a", h.c3.clone()).await, "the oldest map was evicted");
    assert!(cached("a", h.c2.clone()).await, "the new map is stored");
    assert!(ctx.last_commit_stats().evicted_rows >= 1);
    let size = rows::total_size(ctx.store().reader()).await.unwrap();
    assert!(size <= total, "{size} > {total}");
}

#[tokio::test]
async fn a_partial_answer_queues_one_job_that_fills_the_entry() {
    let f = Fixture::new().await;
    let h = history(&f).await;
    // A budget of nothing: the walk stops before it finds a single commit.
    f.ctx().set_last_commit_policy(LastCommitPolicy {
        cache_bytes: 1 << 30,
        quick_budget: Duration::ZERO,
        job_budget: Duration::from_secs(60),
    });

    let partial = last_commits_for_dir(f.ctx(), h.repo, &h.c3, "").await.unwrap();
    assert_eq!(partial.source, LastCommitSource::Partial);
    assert!(!partial.complete && partial.job_queued);
    assert_eq!(partial.entries.len(), 3);
    assert!(partial.entries.iter().all(|e| e.commit.is_none()));
    assert_eq!(rows_of(&f).await, 0, "a partial map is not stored");

    // Asking again while the job waits queues no second one.
    let again = last_commits_for_dir(f.ctx(), h.repo, &h.c3, "").await.unwrap();
    assert!(again.job_queued);
    assert_eq!(f.ctx().last_commit_stats().jobs_queued, 1);
    let queued = jobs::list_jobs(
        f.ctx(),
        &Actor::System,
        JobQuery {
            name: Some(last_commits::JOB.to_owned()),
            ..Default::default()
        },
        PageRequest::first(),
    )
    .await
    .unwrap()
    .items;
    assert_eq!(queued.len(), 1);

    // The worker runs the handler: the map is complete and the next call is a hit.
    last_commits::run_job(f.ctx(), &queued[0].payload).await.unwrap();
    assert_eq!(f.ctx().last_commit_stats().jobs_completed, 1);
    let done = last_commits_for_dir(f.ctx(), h.repo, &h.c3, "").await.unwrap();
    assert_eq!(done.source, LastCommitSource::Cache);
    assert!(done.complete);
    assert_eq!(done.get("b"), Some(h.c3.as_str()));
    assert_eq!(done.get("README"), Some(h.c1.as_str()));

    // Running it again is harmless.
    last_commits::run_job(f.ctx(), &queued[0].payload).await.unwrap();
    let broken = last_commits::run_job(f.ctx(), "{").await.unwrap_err();
    assert!(!broken.retryable);
}

#[tokio::test]
async fn deleting_a_repository_drops_its_cached_maps() {
    let f = Fixture::new().await;
    generous(&f);
    let h = history(&f).await;
    last_commits_for_dir(f.ctx(), h.repo, &h.c3, "").await.unwrap();
    last_commits_for_dir(f.ctx(), h.repo, &h.c3, "a").await.unwrap();
    assert_eq!(rows_of(&f).await, 2);

    repos::delete_repository(f.ctx(), &user(f.alice, false), RepoRef::name("alice", "demo"))
        .await
        .unwrap();
    assert_eq!(rows_of(&f).await, 0);
    // A job that finds its repository gone is done.
    let payload = format!(r#"{{"repo":{},"commit":"{}","dir":"a"}}"#, h.repo.get(), h.c3);
    last_commits::run_job(f.ctx(), &payload).await.unwrap();
}

#[tokio::test]
async fn bad_input_and_a_missing_directory_are_refused() {
    let f = Fixture::new().await;
    generous(&f);
    let h = history(&f).await;
    let invalid = |field: &'static str| Error::invalid(field, codes::INVALID);
    assert_eq!(
        last_commits_for_dir(f.ctx(), h.repo, "main", "").await,
        Err(invalid("commit"))
    );
    assert_eq!(
        last_commits_for_dir(f.ctx(), h.repo, &h.c1, "a/../b").await,
        Err(invalid("dir"))
    );
    assert_eq!(
        last_commits_for_dir(f.ctx(), h.repo, &h.c1, "nope").await,
        Err(Error::NotFound)
    );
    // A file is no directory.
    assert_eq!(
        last_commits_for_dir(f.ctx(), h.repo, &h.c1, "README").await,
        Err(Error::NotFound)
    );
    assert_eq!(
        last_commits_for_dir(f.ctx(), RepoId::new(9999), &h.c1, "").await,
        Err(Error::NotFound)
    );
    assert_eq!(rows_of(&f).await, 0);
}

#[tokio::test]
async fn with_the_cache_off_every_call_walks_and_nothing_is_stored() {
    let f = Fixture::new().await;
    let h = history(&f).await;
    f.ctx().set_last_commit_policy(LastCommitPolicy {
        cache_bytes: 0,
        quick_budget: Duration::from_secs(60),
        job_budget: Duration::from_secs(60),
    });
    for _ in 0..2 {
        let map = last_commits_for_dir(f.ctx(), h.repo, &h.c3, "").await.unwrap();
        assert_eq!(map.source, LastCommitSource::Computed);
    }
    assert_eq!(rows_of(&f).await, 0);
    assert_eq!(f.ctx().last_commit_stats().hits, 0);
}
