//! The job queue end to end on a real database: restart, retries, uniqueness, shutdown, delays, workers.

use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cove_jobs::{
    Enqueued, Job, JobError, ListJobs, NewJob, NowFn, Options, Registry, Runner, Schedule, enqueue,
    enqueue_now, stats,
};
use cove_store::jobs;
use cove_store::{Store, StoreOptions, Timestamp};

fn fast() -> Options {
    let mut o = Options::default();
    o.workers = 2;
    o.poll_interval = Duration::from_millis(10);
    o.backoff_base = Duration::from_millis(20);
    o.backoff_max = Duration::from_millis(200);
    o.shutdown_grace = Duration::from_secs(5);
    o
}

fn system_clock() -> NowFn {
    Arc::new(Timestamp::now)
}

async fn open(dir: &tempfile::TempDir) -> Store {
    Store::open(StoreOptions::in_dir(dir.path())).await.unwrap()
}

async fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..500 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn all(store: &Store, state: Option<&str>) -> Vec<jobs::JobRow> {
    jobs::list(
        store.reader(),
        &ListJobs {
            state,
            limit: 1000,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_job_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let job = NewJob::new("ping").payload(&serde_json::json!({"n": 7})).unwrap();
    enqueue_now(&store, &job, Timestamp::now()).await.unwrap();
    // No runner yet: the instance is "stopped". Reopen the database like a new process.
    store.close().await;
    let store = open(&dir).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    let log = Arc::clone(&seen);
    registry.register("ping", move |_: (), job: Job| {
        let log = Arc::clone(&log);
        async move {
            let value: serde_json::Value = job.payload()?;
            log.lock().unwrap().push(value["n"].as_i64().unwrap());
            Ok(())
        }
    });
    let runner = Runner::start(store.clone(), (), registry, vec![], system_clock(), fast())
        .await
        .unwrap();
    wait_for("the job", || !seen.lock().unwrap().is_empty()).await;
    assert_eq!(*seen.lock().unwrap(), vec![7]);
    runner.stop().await;
    wait_for_empty(&store).await;
}

async fn wait_for_empty(store: &Store) {
    for _ in 0..500 {
        if all(store, None).await.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the queue is not empty");
}

#[tokio::test]
async fn a_job_running_when_the_process_died_runs_again() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let now = Timestamp::now();
    enqueue_now(&store, &NewJob::new("ping"), now).await.unwrap();
    // A worker of the dead process took it and never finished: its lease is still in the future.
    let mut tx = store.write().await.unwrap();
    let until = now.checked_add(Duration::from_secs(3600)).unwrap();
    assert!(
        jobs::claim(&mut tx, "dead-runner", now, until)
            .await
            .unwrap()
            .is_some()
    );
    tx.commit().await.unwrap();
    let runs = Arc::new(AtomicU32::new(0));
    let mut registry = Registry::new();
    let counter = Arc::clone(&runs);
    registry.register("ping", move |_: (), job: Job| {
        let counter = Arc::clone(&counter);
        async move {
            assert_eq!(job.attempt, 2, "the interrupted attempt counts");
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });
    let runner = Runner::start(store.clone(), (), registry, vec![], system_clock(), fast())
        .await
        .unwrap();
    wait_for("the recovered job", || runs.load(Ordering::SeqCst) == 1).await;
    runner.stop().await;
}

#[tokio::test]
async fn a_failing_job_is_retried_with_backoff_then_parked_dead() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let times = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    let log = Arc::clone(&times);
    registry.register("flaky", move |_: (), job: Job| {
        let log = Arc::clone(&log);
        async move {
            log.lock().unwrap().push((job.attempt, std::time::Instant::now()));
            Err(JobError::retryable(format!("attempt {} failed", job.attempt)))
        }
    });
    let runner = Runner::start(store.clone(), (), registry, vec![], system_clock(), fast())
        .await
        .unwrap();
    enqueue_now(&store, &NewJob::new("flaky").max_attempts(3), Timestamp::now())
        .await
        .unwrap();
    wait_for("three attempts", || times.lock().unwrap().len() == 3).await;
    // Give the runner time to record the last outcome.
    let mut dead = Vec::new();
    for _ in 0..200 {
        dead = all(&store, Some("dead")).await;
        if !dead.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].attempts, 3);
    assert_eq!(dead[0].last_error.as_deref(), Some("attempt 3 failed"));
    let (first_gap, second_gap) = {
        let times = times.lock().unwrap();
        (times[1].1 - times[0].1, times[2].1 - times[1].1)
    };
    // Base 20 ms, then 40 ms, each spread by 20 %: the second wait is clearly longer.
    assert!(first_gap >= Duration::from_millis(15), "{first_gap:?}");
    assert!(second_gap >= Duration::from_millis(30), "{second_gap:?}");
    assert_eq!(runner.metrics().retried, 2);
    assert_eq!(runner.metrics().dead, 1);
    runner.stop().await;

    // The dead job can be retried and runs again with fresh attempts.
    let mut tx = store.write().await.unwrap();
    assert!(
        jobs::retry_dead(&mut tx, dead[0].id, Timestamp::now())
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(all(&store, Some("pending")).await[0].attempts, 0);
}

#[tokio::test]
async fn a_permanent_error_parks_the_job_at_once_and_a_missing_handler_too() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let mut registry = Registry::new();
    registry.register("bad", |_: (), _: Job| async { Err(JobError::permanent("nope")) });
    let runner = Runner::start(store.clone(), (), registry, vec![], system_clock(), fast())
        .await
        .unwrap();
    let now = Timestamp::now();
    enqueue_now(&store, &NewJob::new("bad"), now).await.unwrap();
    enqueue_now(&store, &NewJob::new("unknown"), now).await.unwrap();
    for _ in 0..300 {
        if all(&store, Some("dead")).await.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let dead = all(&store, Some("dead")).await;
    assert_eq!(dead.len(), 2);
    assert!(dead.iter().all(|j| j.attempts == 1));
    assert!(dead.iter().any(|j| j.last_error.as_deref() == Some("nope")));
    assert!(
        dead.iter()
            .any(|j| j.last_error.as_deref().unwrap().contains("no handler"))
    );
    let counts = stats(&store).await.unwrap();
    assert_eq!(counts.len(), 2);
    runner.stop().await;
}

#[tokio::test]
async fn a_panicking_handler_is_a_retryable_failure() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let mut registry = Registry::new();
    registry.register("boom", |_: (), _: Job| async {
        if true {
            panic!("boom");
        }
        Ok(())
    });
    let runner = Runner::start(store.clone(), (), registry, vec![], system_clock(), fast())
        .await
        .unwrap();
    enqueue_now(&store, &NewJob::new("boom").max_attempts(1), Timestamp::now())
        .await
        .unwrap();
    for _ in 0..300 {
        if !all(&store, Some("dead")).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let dead = all(&store, Some("dead")).await;
    assert_eq!(dead[0].last_error.as_deref(), Some("the handler panicked"));
    assert_eq!(runner.metrics().panicked, 1);
    runner.stop().await;
}

#[tokio::test]
async fn a_unique_job_is_not_queued_twice() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let now = Timestamp::now();
    let job = NewJob::new("once").unique("k");
    let first = enqueue_now(&store, &job, now).await.unwrap();
    let second = enqueue_now(&store, &job, now).await.unwrap();
    assert!(matches!(first, Enqueued::Queued(_)));
    assert_eq!(second, Enqueued::Duplicate(first.id()));
    // Another key, and a job without a key, are independent.
    assert!(matches!(
        enqueue_now(&store, &NewJob::new("once").unique("other"), now)
            .await
            .unwrap(),
        Enqueued::Queued(_)
    ));
    assert_eq!(all(&store, None).await.len(), 2);
    // While it runs it still counts.
    let mut tx = store.write().await.unwrap();
    jobs::claim(
        &mut tx,
        "w",
        now,
        now.checked_add(Duration::from_secs(60)).unwrap(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(
        enqueue_now(&store, &job, now).await.unwrap(),
        Enqueued::Duplicate(_)
    ));
}

#[tokio::test]
async fn a_dead_job_does_not_block_its_unique_key() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let now = Timestamp::now();
    let job = NewJob::new("once").unique("k").max_attempts(1);
    let id = enqueue_now(&store, &job, now).await.unwrap().id();
    let mut tx = store.write().await.unwrap();
    jobs::claim(
        &mut tx,
        "w",
        now,
        now.checked_add(Duration::from_secs(60)).unwrap(),
    )
    .await
    .unwrap();
    assert!(jobs::bury(&mut tx, id, "w", "failed", now).await.unwrap());
    tx.commit().await.unwrap();
    let again = enqueue_now(&store, &job, now).await.unwrap();
    assert!(matches!(again, Enqueued::Queued(new) if new != id));
    // Retrying the dead one now collides with the live job of the same key.
    let mut tx = store.write().await.unwrap();
    let error = jobs::retry_dead(&mut tx, id, now).await.unwrap_err();
    assert!(error.is_conflict());
}

#[tokio::test]
async fn shutdown_waits_for_running_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let started = Arc::new(AtomicU32::new(0));
    let finished = Arc::new(AtomicU32::new(0));
    let mut registry = Registry::new();
    let (s, f) = (Arc::clone(&started), Arc::clone(&finished));
    registry.register("slow", move |_: (), _: Job| {
        let (s, f) = (Arc::clone(&s), Arc::clone(&f));
        async move {
            s.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(400)).await;
            f.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });
    let runner = Runner::start(store.clone(), (), registry, vec![], system_clock(), fast())
        .await
        .unwrap();
    enqueue_now(&store, &NewJob::new("slow"), Timestamp::now())
        .await
        .unwrap();
    wait_for("the start", || started.load(Ordering::SeqCst) == 1).await;
    let report = runner.stop().await;
    assert_eq!(
        finished.load(Ordering::SeqCst),
        1,
        "stop returned before the job finished"
    );
    assert_eq!(report.interrupted, 0);
    assert!(all(&store, None).await.is_empty(), "the finished job is removed");
}

#[tokio::test]
async fn shutdown_interrupts_after_the_grace_and_the_job_is_pending_again() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let started = Arc::new(AtomicU32::new(0));
    let mut registry = Registry::new();
    let s = Arc::clone(&started);
    registry.register("stuck", move |_: (), _: Job| {
        let s = Arc::clone(&s);
        async move {
            s.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(())
        }
    });
    let mut options = fast();
    options.shutdown_grace = Duration::from_millis(100);
    let runner = Runner::start(store.clone(), (), registry, vec![], system_clock(), options)
        .await
        .unwrap();
    enqueue_now(&store, &NewJob::new("stuck"), Timestamp::now())
        .await
        .unwrap();
    wait_for("the start", || started.load(Ordering::SeqCst) == 1).await;
    let report = runner.stop().await;
    assert_eq!(report.interrupted, 1);
    let pending = all(&store, Some("pending")).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].attempts, 0, "the interrupted attempt does not count");
}

/// A clock the test moves.
fn manual(start: Timestamp) -> (Arc<AtomicI64>, NowFn) {
    let millis = Arc::new(AtomicI64::new(start.as_unix_millis()));
    let m = Arc::clone(&millis);
    (
        millis,
        Arc::new(move || Timestamp::from_unix_millis(m.load(Ordering::SeqCst))),
    )
}

#[tokio::test]
async fn a_delayed_job_does_not_run_before_its_time() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let start = Timestamp::from_unix_millis(1_800_000_000_000);
    let (millis, now) = manual(start);
    let runs = Arc::new(AtomicU32::new(0));
    let mut registry = Registry::new();
    let r = Arc::clone(&runs);
    registry.register("later", move |_: (), _: Job| {
        let r = Arc::clone(&r);
        async move {
            r.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });
    let runner = Runner::start(store.clone(), (), registry, vec![], now, fast())
        .await
        .unwrap();
    enqueue_now(
        &store,
        &NewJob::new("later").delay(Duration::from_secs(3600)),
        start,
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    millis.store(start.as_unix_millis() + 3_599_000, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(runs.load(Ordering::SeqCst), 0, "one second early");
    millis.store(start.as_unix_millis() + 3_600_000, Ordering::SeqCst);
    wait_for("the delayed job", || runs.load(Ordering::SeqCst) == 1).await;
    runner.stop().await;
}

#[tokio::test]
async fn higher_priority_runs_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let now = Timestamp::now();
    for (name, priority) in [("low", 0), ("high", 10), ("mid", 5)] {
        let job = NewJob::new("order").payload(&name).unwrap().priority(priority);
        enqueue_now(&store, &job, now).await.unwrap();
    }
    let order = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    let log = Arc::clone(&order);
    registry.register("order", move |_: (), job: Job| {
        let log = Arc::clone(&log);
        async move {
            log.lock().unwrap().push(job.payload::<String>()?);
            Ok(())
        }
    });
    let mut options = fast();
    options.workers = 1;
    let runner = Runner::start(store, (), registry, vec![], system_clock(), options)
        .await
        .unwrap();
    wait_for("three jobs", || order.lock().unwrap().len() == 3).await;
    assert_eq!(*order.lock().unwrap(), ["high", "mid", "low"]);
    runner.stop().await;
}

#[tokio::test]
async fn concurrent_workers_never_run_a_job_twice() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let now = Timestamp::now();
    for n in 0..150 {
        enqueue_now(&store, &NewJob::new("n").payload(&n).unwrap(), now)
            .await
            .unwrap();
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    let log = Arc::clone(&seen);
    registry.register("n", move |_: (), job: Job| {
        let log = Arc::clone(&log);
        async move {
            tokio::time::sleep(Duration::from_millis(2)).await;
            log.lock().unwrap().push(job.id);
            Ok(())
        }
    });
    let mut options = fast();
    options.workers = 8;
    let runner = Runner::start(store.clone(), (), registry, vec![], system_clock(), options)
        .await
        .unwrap();
    wait_for("all jobs", || seen.lock().unwrap().len() >= 150).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 150);
        assert_eq!(seen.iter().collect::<HashSet<_>>().len(), 150, "a job ran twice");
    }
    runner.stop().await;
}

#[tokio::test]
async fn a_job_queued_in_a_rolled_back_transaction_does_not_exist() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let mut tx = store.write().await.unwrap();
    enqueue(&mut tx, &NewJob::new("x"), Timestamp::now())
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(all(&store, None).await.is_empty());
    // Dropping without a commit does the same.
    let mut tx = store.write().await.unwrap();
    enqueue(&mut tx, &NewJob::new("x"), Timestamp::now())
        .await
        .unwrap();
    drop(tx);
    assert!(all(&store, None).await.is_empty());
    // Committed, it is there.
    let mut tx = store.write().await.unwrap();
    enqueue(&mut tx, &NewJob::new("x"), Timestamp::now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(all(&store, None).await.len(), 1);
}

#[tokio::test]
async fn a_periodic_task_runs_on_its_interval_and_a_restart_does_not_repeat_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let start = Timestamp::from_unix_millis(1_800_000_000_000);
    let (millis, now) = manual(start);
    let runs = Arc::new(AtomicU32::new(0));
    let handlers = |runs: &Arc<AtomicU32>| {
        let mut registry = Registry::new();
        let r = Arc::clone(runs);
        registry.register("tick", move |_: (), _: Job| {
            let r = Arc::clone(&r);
            async move {
                r.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });
        registry
    };
    let schedule =
        || vec![Schedule::every(NewJob::new("tick"), Duration::from_secs(600)).jitter(Duration::ZERO)];
    let runner = Runner::start(
        store.clone(),
        (),
        handlers(&runs),
        schedule(),
        now.clone(),
        fast(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "the first run is one interval after the first start"
    );
    millis.store(start.as_unix_millis() + 601_000, Ordering::SeqCst);
    wait_for("the first run", || runs.load(Ordering::SeqCst) == 1).await;
    runner.stop().await;

    // Restart a minute later: not due yet, so nothing runs.
    millis.store(start.as_unix_millis() + 660_000, Ordering::SeqCst);
    let runner = Runner::start(
        store.clone(),
        (),
        handlers(&runs),
        schedule(),
        now.clone(),
        fast(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1, "a restart repeated the run");
    // After the next interval it runs again, once, even though several polls pass.
    millis.store(start.as_unix_millis() + 1_300_000, Ordering::SeqCst);
    wait_for("the second run", || runs.load(Ordering::SeqCst) == 2).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    runner.stop().await;
}

#[tokio::test]
async fn old_dead_jobs_are_purged_by_the_built_in_task() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let start = Timestamp::from_unix_millis(1_800_000_000_000);
    let (millis, now) = manual(start);
    let id = enqueue_now(&store, &NewJob::new("x").max_attempts(1), start)
        .await
        .unwrap()
        .id();
    let mut tx = store.write().await.unwrap();
    jobs::claim(
        &mut tx,
        "w",
        start,
        start.checked_add(Duration::from_secs(60)).unwrap(),
    )
    .await
    .unwrap();
    jobs::bury(&mut tx, id, "w", "e", start).await.unwrap();
    tx.commit().await.unwrap();
    let mut options = fast();
    options.dead_retention = Duration::from_secs(7 * 24 * 3600);
    let runner = Runner::start(store.clone(), (), Registry::new(), vec![], now, options)
        .await
        .unwrap();
    // Let the scheduler see the task at the start time first.
    tokio::time::sleep(Duration::from_millis(100)).await;
    millis.store(start.as_unix_millis() + 8 * 24 * 3600 * 1000, Ordering::SeqCst);
    for _ in 0..300 {
        if all(&store, None).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(all(&store, None).await.is_empty());
    runner.stop().await;
}
