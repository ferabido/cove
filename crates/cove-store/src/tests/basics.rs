//! Connection settings, error mapping, typed ids and timestamps in SQL.

#[cfg(not(feature = "pg-store"))]
use std::time::Duration;

use super::{open_temp, set};
use crate::{Id, StoreError, Timestamp, meta};
#[cfg(not(feature = "pg-store"))]
use crate::{Store, StoreOptions};

#[cfg(not(feature = "pg-store"))]
#[tokio::test]
async fn connections_are_configured() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = StoreOptions::in_dir(dir.path());
    options.busy_timeout = Duration::from_millis(1_234);
    let store = Store::open(options).await.unwrap();

    let mut tx = store.write().await.unwrap();
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&mut tx)
        .await
        .unwrap();
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut tx)
        .await
        .unwrap();
    let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous")
        .fetch_one(&mut tx)
        .await
        .unwrap();
    let busy: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
        .fetch_one(&mut tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        (journal.as_str(), foreign_keys, synchronous, busy),
        ("wal", 1, 1, 1_234)
    );

    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(store.reader())
        .await
        .unwrap();
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(store.reader())
        .await
        .unwrap();
    let busy: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
        .fetch_one(store.reader())
        .await
        .unwrap();
    assert_eq!((journal.as_str(), foreign_keys, busy), ("wal", 1, 1_234));
    store.close().await;
}

#[cfg(not(feature = "pg-store"))]
#[tokio::test]
async fn readers_cannot_write() {
    let (store, _dir) = open_temp().await;
    let result = sqlx::query("INSERT INTO meta (key, value, updated_at) VALUES ('k', 'v', 0)")
        .execute(store.reader())
        .await;
    assert!(result.is_err());
    assert_eq!(meta::get(store.reader(), "k").await.unwrap(), None);
    store.close().await;
}

#[tokio::test]
async fn errors_are_typed() {
    let (store, _dir) = open_temp().await;
    set(&store, "k", "v").await;

    let mut tx = store.write().await.unwrap();
    tx.savepoint().await.unwrap();
    let duplicate = sqlx::query("INSERT INTO meta (key, value, updated_at) VALUES ('k', 'w', 0)")
        .execute(&mut tx)
        .await
        .map_err(StoreError::from)
        .unwrap_err();
    tx.rollback_to_savepoint().await.unwrap();
    assert!(duplicate.is_conflict(), "{duplicate:?}");

    let missing = sqlx::query_scalar::<_, String>("SELECT value FROM meta WHERE key = 'missing'")
        .fetch_one(&mut tx)
        .await
        .map_err(StoreError::from)
        .unwrap_err();
    assert!(missing.is_not_found(), "{missing:?}");

    tx.savepoint().await.unwrap();
    let null = sqlx::query("INSERT INTO meta (key, value, updated_at) VALUES ('n', NULL, 0)")
        .execute(&mut tx)
        .await
        .map_err(StoreError::from)
        .unwrap_err();
    tx.rollback_to_savepoint().await.unwrap();
    assert!(matches!(null, StoreError::Constraint { .. }), "{null:?}");

    sqlx::raw_sql(
        "CREATE TABLE parent (id INTEGER NOT NULL PRIMARY KEY); \
         CREATE TABLE child (id INTEGER NOT NULL PRIMARY KEY, parent_id INTEGER NOT NULL REFERENCES parent (id));",
    )
    .execute(&mut tx)
    .await
    .unwrap();
    let orphan = sqlx::query("INSERT INTO child (id, parent_id) VALUES (1, 99)")
        .execute(&mut tx)
        .await
        .map_err(StoreError::from)
        .unwrap_err();
    assert!(matches!(orphan, StoreError::ForeignKey { .. }), "{orphan:?}");
    tx.rollback().await.unwrap();

    store.close().await;
    assert!(matches!(store.write().await.unwrap_err(), StoreError::Closed));
    assert!(matches!(store.read().await.unwrap_err(), StoreError::Closed));
}

/// The documented shape of a query function that runs several queries on one connection.
async fn two_values<C>(conn: &mut C) -> (Option<String>, Option<String>)
where
    for<'c> &'c mut C: sqlx::Executor<'c, Database = crate::db::Db>,
{
    let a = meta::get(&mut *conn, "a").await.unwrap();
    let b = meta::get(&mut *conn, "b").await.unwrap();
    (a, b)
}

#[tokio::test]
async fn helpers_take_either_transaction() {
    let (store, _dir) = open_temp().await;
    let mut tx = store.write().await.unwrap();
    meta::set(&mut tx, "a", "1", Timestamp::now()).await.unwrap();
    assert_eq!(two_values(&mut tx).await, (Some("1".to_owned()), None));
    tx.commit().await.unwrap();
    let mut read = store.read().await.unwrap();
    assert_eq!(two_values(&mut read).await, (Some("1".to_owned()), None));
    read.finish().await.unwrap();
    store.close().await;
}

enum UserMarker {}
type UserId = Id<UserMarker>;

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Row {
    id: UserId,
    at: Timestamp,
}

#[tokio::test]
async fn ids_and_timestamps_are_integers_in_sql() {
    let (store, _dir) = open_temp().await;
    let id = UserId::new(42);
    let at: Timestamp = "2026-12-13T14:25:01.123Z".parse().unwrap();

    // `$1` may appear several times and binds one value.
    let (row, kind): (Row, String) = {
        let row = sqlx::query_as::<_, Row>("SELECT $1 AS id, $2 AS at WHERE $1 = 42")
            .bind(id)
            .bind(at)
            .fetch_one(store.reader())
            .await
            .unwrap();
        #[cfg(not(feature = "pg-store"))]
        const KIND: &str = "SELECT typeof($1) || ',' || typeof($2)";
        #[cfg(feature = "pg-store")]
        const KIND: &str = "SELECT pg_typeof($1)::text || ',' || pg_typeof($2)::text";
        let kind = sqlx::query_scalar(KIND)
            .bind(id)
            .bind(at)
            .fetch_one(store.reader())
            .await
            .unwrap();
        (row, kind)
    };
    assert_eq!(row, Row { id, at });
    #[cfg(not(feature = "pg-store"))]
    assert_eq!(kind, "integer,integer");
    #[cfg(feature = "pg-store")]
    assert_eq!(kind, "bigint,bigint");
    let millis: i64 = sqlx::query_scalar("SELECT $1")
        .bind(at)
        .fetch_one(store.reader())
        .await
        .unwrap();
    assert_eq!(millis, at.as_unix_millis());
    store.close().await;
}

#[test]
fn ids_format_parse_and_serialize_as_numbers() {
    let id = UserId::new(7);
    assert_eq!(id.to_string(), "7");
    assert_eq!(format!("{id:?}"), "Id<UserMarker>(7)");
    assert_eq!("7".parse::<UserId>().unwrap(), id);
    assert!("seven".parse::<UserId>().is_err());
    assert_eq!(i64::from(id), 7);
    assert_eq!(serde_json::to_string(&id).unwrap(), "7");
    assert_eq!(serde_json::from_str::<UserId>("7").unwrap(), id);
    assert!(UserId::new(1) < UserId::new(2));
}
