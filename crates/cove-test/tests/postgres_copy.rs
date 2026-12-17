//! The copy tool between SQLite and PostgreSQL (E14.15) on an instance made through the services:
//! SQLite to PostgreSQL, compared table by table, and back to a new SQLite database, compared again.
//! Opt-in: `cargo test -p cove-test --features postgres --test postgres_copy` with
//! `COVE_TEST_POSTGRES_URL` set (scripts/test-postgres.sh). Without the variable the test returns at once.
#![cfg(feature = "postgres")]

use cove_core::issues::{self, CreateComment, CreateIssue, IssueRef};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Scopes};
use cove_store::pg;
use cove_store::{Store, StoreOptions};
use cove_test::TestServer;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_instance_round_trips_through_postgres() {
    let Ok(url) = std::env::var("COVE_TEST_POSTGRES_URL") else {
        return;
    };
    let server = TestServer::builder().start().await;
    let ctx = server.services();
    let mut alice = None;
    for name in ["alice", "bob", "carol"] {
        let id = users::create_user(
            ctx,
            &Actor::System,
            CreateUser {
                name: name.into(),
                email: format!("{name}@example.org"),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id;
        let created = tokens::create_token(
            ctx,
            &Actor::System,
            CreateToken {
                user: Some(id.into()),
                name: "test".into(),
                scopes: Scopes::parse("all").unwrap(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let actor = tokens::authenticate_token(ctx, created.secret.expose())
            .await
            .unwrap();
        alice.get_or_insert(actor);
    }
    let alice = alice.unwrap();
    let mut demo = None;
    for name in ["demo", "tools"] {
        let repo = repos::create_repository(
            ctx,
            &alice,
            CreateRepository {
                owner: Some(UserRef::Name("alice".into())),
                name: name.into(),
                visibility: Visibility::Public,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        demo.get_or_insert(repo.id);
    }
    let demo = demo.unwrap();
    let mut last = 0;
    for (title, body) in [
        (
            "Crash on start",
            "It crashes with a stack overflow in the parser. Ünïcode: \u{1F980}",
        ),
        ("Docs are wrong", "The quick start says port 3000."),
        ("Feature request", "Please add dark mode."),
    ] {
        let issue = issues::create_issue(
            ctx,
            &alice,
            CreateIssue {
                repo: RepoRef::name("alice", "demo"),
                title: title.into(),
                body: body.into(),
            },
        )
        .await
        .unwrap();
        issues::create_comment(
            ctx,
            &alice,
            CreateComment {
                issue: IssueRef::new(demo, issue.number),
                body: format!("A comment on {title}"),
            },
        )
        .await
        .unwrap();
        last = issue.number;
    }
    assert_eq!(last, 3);
    let schema = "t_roundtrip";
    let admin = pg::connect(&url, 1).await.unwrap();
    pg::execute(&admin, "CREATE EXTENSION IF NOT EXISTS pg_trgm SCHEMA public")
        .await
        .ok();
    pg::execute(&admin, &format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .await
        .unwrap();
    let pool = pg::connect_in_schema(&url, schema, 4).await.unwrap();

    let report = pg::copy::copy_to_postgres(server.store(), &pool, |_| {})
        .await
        .unwrap();
    assert!(report.rows() > 10, "{report:?}");
    // SQLite's full-text shadow tables are the only ones that are not copied.
    assert!(
        report
            .skipped
            .iter()
            .all(|t| t.contains("search") || t.contains("fts")),
        "{:?}",
        report.skipped
    );
    assert_eq!(pg::copy::verify(server.store(), &pool).await.unwrap(), vec![]);

    // The data is usable on PostgreSQL: the generated search columns find the issue, and the identity
    // sequences continue after the highest id.
    assert_eq!(
        pg::scalar(
            &pool,
            "SELECT count(*) FROM issues WHERE search @@ to_tsquery('simple', 'crash:*')"
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(
        pg::scalar(&pool, "SELECT count(*) FROM issue_timeline WHERE kind = 'comment' AND search @@ to_tsquery('simple', 'docs')")
            .await
            .unwrap(),
        1
    );
    let max_user = pg::scalar(&pool, "SELECT max(id) FROM users").await.unwrap();
    let next_user = pg::scalar(&pool, "SELECT nextval(pg_get_serial_sequence('users', 'id'))")
        .await
        .unwrap();
    assert!(next_user > max_user, "{next_user} {max_user}");

    // Copying into a database that holds data is refused.
    let again = pg::copy::copy_to_postgres(server.store(), &pool, |_| {}).await;
    assert!(again.is_err());

    // And back into a new SQLite database; the full-text tables are filled by the triggers.
    let dir = tempfile::tempdir().unwrap();
    let back = Store::open(StoreOptions::in_dir(dir.path())).await.unwrap();
    let restored = pg::copy::copy_to_sqlite(&pool, &back, |_| {}).await.unwrap();
    assert_eq!(restored.rows(), report.rows());
    assert_eq!(pg::copy::verify(&back, &pool).await.unwrap(), vec![]);
    pg::execute(&admin, &format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .await
        .unwrap();
    server.shutdown().await;
}
