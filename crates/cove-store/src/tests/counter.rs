//! The query counter: exact per call, nested, separate for concurrent calls.

use super::{open_temp, set};
use crate::{QueryCounter, Store, Timestamp, count_queries, meta, propagate_query_scope};

/// Runs `n` queries, yielding between them so that concurrent calls interleave.
async fn run_queries(store: &Store, n: usize) {
    for _ in 0..n {
        meta::get(store.reader(), "k").await.unwrap();
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn counts_exactly_the_queries_of_a_call() {
    let (store, _dir) = open_temp().await;
    set(&store, "k", "v").await;

    let ((), queries) = count_queries(async {
        // Two writes in one transaction: BEGIN and COMMIT are not counted.
        let mut tx = store.write().await.unwrap();
        meta::set(&mut tx, "a", "1", Timestamp::now()).await.unwrap();
        meta::set(&mut tx, "b", "2", Timestamp::now()).await.unwrap();
        tx.commit().await.unwrap();
        // One read on the pool, two in a read transaction, one that fetches many rows.
        meta::get(store.reader(), "a").await.unwrap();
        let mut read = store.read().await.unwrap();
        meta::get(&mut read, "a").await.unwrap();
        meta::get(&mut read, "b").await.unwrap();
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM meta ORDER BY key")
            .fetch_all(&mut read)
            .await
            .unwrap();
        assert_eq!(rows.len(), 3);
        read.finish().await.unwrap();
    })
    .await;
    assert_eq!(queries, 6);

    // Nothing ran: zero.
    let ((), queries) = count_queries(async {}).await;
    assert_eq!(queries, 0);
    store.close().await;
}

#[tokio::test]
async fn scopes_nest() {
    let (store, _dir) = open_temp().await;
    let inner = QueryCounter::new();
    let ((), outer) = count_queries(async {
        run_queries(&store, 1).await;
        inner.scope(run_queries(&store, 2)).await;
        assert_eq!(inner.get(), 2);
    })
    .await;
    assert_eq!(outer, 3);
    assert_eq!(inner.get(), 2);
    store.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_calls_count_separately() {
    let (store, _dir) = open_temp().await;

    // Calls on other tasks at the same time.
    let tasks: Vec<_> = (1..=16)
        .map(|n| {
            let store = store.clone();
            tokio::spawn(async move { (n, count_queries(run_queries(&store, n)).await.1) })
        })
        .collect();
    for task in tasks {
        let (n, queries) = task.await.unwrap();
        assert_eq!(queries, n as u64);
    }

    // Calls interleaved within one task.
    let (((), a), ((), b)) = tokio::join!(
        count_queries(run_queries(&store, 3)),
        count_queries(run_queries(&store, 5))
    );
    assert_eq!((a, b), (3, 5));
    store.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawned_work_counts_only_when_propagated() {
    let (store, _dir) = open_temp().await;
    let ((), queries) = count_queries(async {
        let detached = store.clone();
        tokio::spawn(async move { run_queries(&detached, 1).await })
            .await
            .unwrap();
        let carried = store.clone();
        tokio::spawn(propagate_query_scope(
            async move { run_queries(&carried, 2).await },
        ))
        .await
        .unwrap();
    })
    .await;
    assert_eq!(queries, 2);
    store.close().await;
}

#[tokio::test]
async fn the_store_total_counts_everything() {
    let (store, _dir) = open_temp().await;
    let before = store.query_total();
    run_queries(&store, 2).await;
    count_queries(run_queries(&store, 3)).await;
    assert_eq!(store.query_total() - before, 5);
    store.close().await;
}
