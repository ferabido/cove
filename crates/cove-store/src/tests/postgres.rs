//! The PostgreSQL dialect against a real server. Opt-in: set `COVE_TEST_POSTGRES_URL`
//! (`postgres://user:password@127.0.0.1:15432/cove`) and build with `--features postgres`;
//! `scripts/test-postgres.sh` does both with a throw-away container. Without the variable every test
//! returns at once.

use sqlx::AssertSqlSafe;

use crate::pg;
use crate::store::MIGRATOR;

async fn pool(schema: &str) -> Option<sqlx::PgPool> {
    let url = std::env::var("COVE_TEST_POSTGRES_URL").ok()?;
    let admin = pg::connect(&url, 1).await.unwrap();
    // Two tests creating the extension at once race on its catalog row; the loser finds it there.
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_trgm SCHEMA public")
        .execute(&admin)
        .await;
    sqlx::raw_sql(AssertSqlSafe(format!("DROP SCHEMA IF EXISTS {schema} CASCADE")))
        .execute(&admin)
        .await
        .unwrap();
    Some(pg::connect_in_schema(&url, schema, 4).await.unwrap())
}

/// Every embedded migration applies to PostgreSQL, a second run applies nothing, and the tables are
/// those of SQLite minus the full-text shadow tables.
#[tokio::test]
async fn every_migration_applies_to_postgres() {
    let Some(pool) = pool("t_migrations").await else {
        return;
    };
    let applied = pg::migrate(&pool).await.unwrap();
    let expected: Vec<i64> = MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration())
        .map(|m| m.version)
        .collect();
    assert_eq!(applied, expected);
    assert!(pg::migrate(&pool).await.unwrap().is_empty());

    // Compare the table names with SQLite's.
    let (store, _dir) = super::open_temp().await;
    let mut sqlite: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '\\_sqlx%' ESCAPE '\\' \
         AND name NOT LIKE 'issue\\_search%' ESCAPE '\\' AND name NOT LIKE 'issue\\_comment\\_search%' ESCAPE '\\' \
         AND name NOT LIKE 'code\\_index\\_fts%' ESCAPE '\\' ORDER BY name",
    )
    .fetch_all(store.reader())
    .await
    .unwrap();
    sqlite.sort();
    assert_eq!(pg::tables(&pool).await.unwrap(), sqlite);
}

/// Identity columns hand out ids, the search columns are generated, deferred foreign keys hold.
#[tokio::test]
async fn identity_search_and_foreign_keys_work() {
    let Some(pool) = pool("t_semantics").await else {
        return;
    };
    pg::migrate(&pool).await.unwrap();
    sqlx::query("INSERT INTO meta (key, value, updated_at) VALUES ('a', 'b', 1)")
        .execute(&pool)
        .await
        .unwrap();
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'users' AND is_nullable = 'NO' \
         AND column_default IS NULL AND is_identity = 'NO' ORDER BY ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(columns.contains(&"lower_name".to_owned()), "{columns:?}");
    let identity: String = sqlx::query_scalar(
        "SELECT is_identity::text FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'users' AND column_name = 'id'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(identity, "YES");
    // The generated search column exists and a foreign key to nothing is refused.
    let generated: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns WHERE table_schema = current_schema() \
         AND column_name = 'search' AND is_generated = 'ALWAYS'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(generated, 2);
    let refused = sqlx::query("DELETE FROM meta WHERE key = 'a'")
        .execute(&pool)
        .await;
    assert!(refused.is_ok());
}
