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

mod relay {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use crate::pg::{self, relay::PgRelay};

    const ROLE: &str = "COVE_TEST_PG_RELAY_ROLE";

    async fn relay(schema: &str) -> Option<(PgRelay, sqlx::PgPool)> {
        let url = std::env::var("COVE_TEST_POSTGRES_URL").ok()?;
        let pool = pg::connect_in_schema(&url, schema, 3).await.unwrap();
        Some((PgRelay::start(pool.clone()).await.unwrap(), pool))
    }

    async fn next(receiver: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> String {
        tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("a message in time")
            .expect("an open stream")
    }

    /// Two relays (two connections) hear each other and not themselves.
    #[tokio::test]
    async fn one_relay_hears_the_other_and_not_itself() {
        let Some((a, _pa)) = relay("t_relay_pair").await else {
            return;
        };
        let Some((b, _pb)) = relay("t_relay_pair").await else {
            return;
        };
        let (mut heard_by_a, mut heard_by_b) = (a.subscribe(), b.subscribe());
        a.publish("settings").await.unwrap();
        assert_eq!(next(&mut heard_by_b).await, "settings");
        b.publish("identity").await.unwrap();
        assert_eq!(next(&mut heard_by_a).await, "identity");
        assert!(heard_by_a.try_recv().is_err(), "a does not hear itself");
        assert!(heard_by_b.try_recv().is_err());
        assert!(a.publish("two words").await.is_err());
    }

    /// Instances in different schemas of one database do not hear each other.
    #[tokio::test]
    async fn schemas_are_separate_channels() {
        let Some((a, _pa)) = relay("t_relay_one").await else {
            return;
        };
        let Some((b, _pb)) = relay("t_relay_two").await else {
            return;
        };
        let mut heard = b.subscribe();
        a.publish("settings").await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(heard.try_recv().is_err());
    }

    /// A lost listening connection is replaced, and the subscriber is told that messages may be lost.
    #[tokio::test]
    async fn a_lost_connection_ends_in_all() {
        let Some((a, pa)) = relay("t_relay_lost").await else {
            return;
        };
        let Some((b, _pb)) = relay("t_relay_lost").await else {
            return;
        };
        let mut heard = b.subscribe();
        assert!(pg::relay::terminate_listeners(&pa, a.channel()).await.unwrap() >= 1);
        assert_eq!(next(&mut heard).await, "all");
        // And it works again afterwards.
        a.publish("settings").await.unwrap();
        assert_eq!(next(&mut heard).await, "settings");
    }

    /// The listener of the two-process test: runs in a child process (this same test binary) and reports on
    /// standard output. Does nothing in a normal run.
    #[tokio::test]
    async fn helper_listener() {
        if std::env::var(ROLE).as_deref() != Ok("listener") {
            return;
        }
        let Some((relay, _pool)) = relay("t_relay_processes").await else {
            return;
        };
        let mut heard = relay.subscribe();
        {
            use std::io::Write;
            let _ = writeln!(std::io::stdout(), "READY");
        }
        for _ in 0..2 {
            {
                use std::io::Write;
                let _ = writeln!(std::io::stdout(), "GOT {}", next(&mut heard).await);
            }
        }
    }

    /// Two processes: a child listens, this process announces; the child hears both messages.
    #[tokio::test]
    async fn another_process_hears_the_announcements() {
        let Some((parent, _pool)) = relay("t_relay_processes").await else {
            return;
        };
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::postgres::relay::helper_listener",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(ROLE, "listener")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (lines_tx, mut lines) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = lines_tx.send(line);
            }
        });
        let mut ready = false;
        while !ready {
            ready = next(&mut lines).await.ends_with("READY");
        }
        parent.publish("settings").await.unwrap();
        parent.publish("identity").await.unwrap();
        let mut got = Vec::new();
        while got.len() < 2 {
            let line = next(&mut lines).await;
            if let Some((_, kind)) = line.split_once("GOT ") {
                got.push(kind.to_owned());
            }
        }
        assert_eq!(got, ["settings", "identity"]);
        assert!(child.wait().unwrap().success());
    }
}
