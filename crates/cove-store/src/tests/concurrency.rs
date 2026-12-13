//! The writer/reader split: readers are never blocked by a writer, writers serialize.

use std::time::Duration;

use tokio::time::timeout;

use super::{open_temp, set};
use crate::{StoreError, Timestamp, meta};

const NOT_BLOCKED: Duration = Duration::from_secs(5);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn readers_see_the_last_commit_while_a_write_is_open() {
    let (store, _dir) = open_temp().await;
    set(&store, "k", "v1").await;

    let mut write = store.write().await.unwrap();
    meta::set(&mut write, "k", "v2", Timestamp::now()).await.unwrap();
    meta::set(&mut write, "other", "x", Timestamp::now())
        .await
        .unwrap();

    // While the write transaction is open, readers neither wait nor see its changes.
    let read = timeout(NOT_BLOCKED, meta::get(store.reader(), "k"))
        .await
        .expect("reader was blocked");
    assert_eq!(read.unwrap().as_deref(), Some("v1"));
    let mut snapshot = timeout(NOT_BLOCKED, store.read())
        .await
        .expect("reader was blocked")
        .unwrap();
    assert_eq!(
        meta::get(&mut snapshot, "k").await.unwrap().as_deref(),
        Some("v1")
    );
    assert_eq!(meta::get(&mut snapshot, "other").await.unwrap(), None);

    write.commit().await.unwrap();

    // The read transaction keeps its snapshot; new reads see the commit.
    assert_eq!(
        meta::get(&mut snapshot, "k").await.unwrap().as_deref(),
        Some("v1")
    );
    snapshot.finish().await.unwrap();
    assert_eq!(
        meta::get(store.reader(), "k").await.unwrap().as_deref(),
        Some("v2")
    );
    assert_eq!(
        meta::get(store.reader(), "other").await.unwrap().as_deref(),
        Some("x")
    );
    store.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_serialize_without_busy_errors() {
    const WRITERS: i64 = 64;
    const READERS: usize = 8;
    let (store, _dir) = open_temp().await;
    set(&store, "counter", "0").await;

    // Read-modify-write increments: any interleaving of two writers would lose an update.
    let writers: Vec<_> = (0..WRITERS)
        .map(|_| {
            let store = store.clone();
            tokio::spawn(async move {
                let mut tx = store.write().await?;
                let value: i64 = meta::get(&mut tx, "counter").await?.unwrap().parse().unwrap();
                tokio::task::yield_now().await;
                meta::set(&mut tx, "counter", &(value + 1).to_string(), Timestamp::now()).await?;
                tx.commit().await
            })
        })
        .collect();
    let readers: Vec<_> = (0..READERS)
        .map(|_| {
            let store = store.clone();
            tokio::spawn(async move {
                let mut last = 0;
                for _ in 0..50 {
                    let value: i64 = meta::get(store.reader(), "counter")
                        .await?
                        .unwrap()
                        .parse()
                        .unwrap();
                    assert!(value >= last, "a reader went back in time");
                    last = value;
                    tokio::task::yield_now().await;
                }
                Ok::<_, StoreError>(())
            })
        })
        .collect();

    for writer in writers {
        writer.await.unwrap().unwrap();
    }
    for reader in readers {
        reader.await.unwrap().unwrap();
    }
    let value = meta::get(store.reader(), "counter").await.unwrap();
    assert_eq!(value, Some(WRITERS.to_string()));
    store.close().await;
}

#[tokio::test]
async fn dropping_a_write_transaction_rolls_back() {
    let (store, _dir) = open_temp().await;
    set(&store, "k", "v1").await;

    let mut tx = store.write().await.unwrap();
    meta::set(&mut tx, "k", "v2", Timestamp::now()).await.unwrap();
    drop(tx);

    let mut tx = store.write().await.unwrap();
    meta::set(&mut tx, "k2", "x", Timestamp::now()).await.unwrap();
    tx.rollback().await.unwrap();

    assert_eq!(
        meta::get(store.reader(), "k").await.unwrap().as_deref(),
        Some("v1")
    );
    assert_eq!(meta::get(store.reader(), "k2").await.unwrap(), None);
    // The writer connection is usable again.
    set(&store, "k", "v3").await;
    assert_eq!(
        meta::get(store.reader(), "k").await.unwrap().as_deref(),
        Some("v3")
    );
    store.close().await;
}
