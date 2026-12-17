//! Tests of the store against temporary databases.

mod basics;
mod concurrency;
mod counter;
#[cfg(not(feature = "pg-store"))]
mod migrations;
mod orgs;
#[cfg(all(feature = "postgres", not(feature = "pg-store")))]
mod postgres;
mod repos;
mod ssh_keys;

use tempfile::TempDir;

use crate::{Store, StoreOptions, WriteTx, meta};

/// A store in a new temporary data directory. Keep the directory alive as long as the store.
async fn open_temp() -> (Store, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(StoreOptions::in_dir(dir.path())).await.unwrap();
    (store, dir)
}

/// Sets `key` to `value` in its own committed write transaction.
async fn set(store: &Store, key: &str, value: &str) {
    let mut tx: WriteTx = store.write().await.unwrap();
    meta::set(&mut tx, key, value, crate::Timestamp::now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
}
