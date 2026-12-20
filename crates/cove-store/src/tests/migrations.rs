//! Migrations at start: from an empty file, re-open, copy before pending migrations, newer schema.

use std::path::{Path, PathBuf};

use sqlx::migrate::{MigrateError, Migration, MigrationType, Migrator};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{Connection, SqlSafeStr};

use super::set;
use crate::store::MIGRATOR;
use crate::{Store, StoreError, StoreOptions, meta};

fn embedded_versions() -> Vec<i64> {
    MIGRATOR.iter().map(|migration| migration.version).collect()
}

fn newest_embedded() -> i64 {
    *embedded_versions().last().unwrap()
}

/// The embedded migrations plus one more, as a newer binary would have them.
fn newer_migrator() -> Migrator {
    let mut migrations: Vec<Migration> = MIGRATOR.iter().cloned().collect();
    migrations.push(Migration::new(
        newest_embedded() + 1,
        "test only".into(),
        MigrationType::Simple,
        "CREATE TABLE test_extra (id INTEGER NOT NULL PRIMARY KEY)".into_sql_str(),
        false,
    ));
    Migrator::with_migrations(migrations)
}

fn backups(dir: &Path) -> Vec<PathBuf> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.map(|entry| entry.unwrap().path()).collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("{error}"),
    }
}

async fn table_exists(conn: &mut SqliteConnection, name: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = $1)")
        .bind(name)
        .fetch_one(conn)
        .await
        .unwrap()
}

#[tokio::test]
async fn migrates_an_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());
    std::fs::File::create(&options.db_path).unwrap();

    let store = Store::open(options.clone()).await.unwrap();
    let report = store.migration_report();
    assert_eq!(report.applied, embedded_versions());
    assert_eq!(report.backup, None);
    assert_eq!(report.schema_version, newest_embedded());
    assert!(backups(&options.backup_dir).is_empty());

    set(&store, "instance", "test").await;
    assert_eq!(
        meta::get(store.reader(), "instance").await.unwrap().as_deref(),
        Some("test")
    );
    store.close().await;
}

#[tokio::test]
async fn creates_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());

    let store = Store::open(options.clone()).await.unwrap();
    assert!(options.db_path.is_file());
    assert_eq!(store.migration_report().applied, embedded_versions());
    assert_eq!(store.migration_report().backup, None);
    store.close().await;
}

#[tokio::test]
async fn a_missing_directory_is_an_open_error() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path().join("missing"));
    let error = Store::open(options).await.unwrap_err();
    assert!(matches!(error, StoreError::Open { .. }), "{error:?}");
}

#[tokio::test]
async fn reopening_applies_nothing_and_copies_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());
    let store = Store::open(options.clone()).await.unwrap();
    set(&store, "kept", "yes").await;
    store.close().await;

    let store = Store::open(options.clone()).await.unwrap();
    let report = store.migration_report();
    assert!(report.applied.is_empty());
    assert_eq!(report.backup, None);
    assert_eq!(report.schema_version, newest_embedded());
    assert!(backups(&options.backup_dir).is_empty());
    assert_eq!(
        meta::get(store.reader(), "kept").await.unwrap().as_deref(),
        Some("yes")
    );
    store.close().await;
}

#[tokio::test]
async fn a_pending_migration_copies_the_database_first() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());
    let store = Store::open(options.clone()).await.unwrap();
    set(&store, "kept", "yes").await;
    store.close().await;

    let next = newest_embedded() + 1;
    let store = Store::open_with(options.clone(), &newer_migrator())
        .await
        .unwrap();
    let report = store.migration_report().clone();
    assert_eq!(report.applied, vec![next]);
    assert_eq!(report.schema_version, next);
    let backup = report.backup.expect("a copy before the migration");
    assert_eq!(backups(&options.backup_dir), vec![backup.clone()]);
    let name = backup.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("ferabido-cove-"), "{name}");
    assert!(name.ends_with(&format!("Z-before-{next:04}.db")), "{name}");

    // The live database has the new table and the data.
    let mut tx = store.read().await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM test_extra")
        .fetch_one(&mut tx)
        .await
        .unwrap();
    assert_eq!(count, 0);
    tx.finish().await.unwrap();
    assert_eq!(
        meta::get(store.reader(), "kept").await.unwrap().as_deref(),
        Some("yes")
    );
    store.close().await;

    // The copy is the database as it was before: the data, the old schema version, no new table.
    let mut copy =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&backup).read_only(true))
            .await
            .unwrap();
    assert_eq!(
        meta::get(&mut copy, "kept").await.unwrap().as_deref(),
        Some("yes")
    );
    assert!(!table_exists(&mut copy, "test_extra").await);
    let version: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&mut copy)
        .await
        .unwrap();
    assert_eq!(version, newest_embedded());
    copy.close().await.unwrap();
}

#[tokio::test]
async fn a_new_database_is_not_copied() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());
    let store = Store::open_with(options.clone(), &newer_migrator())
        .await
        .unwrap();
    assert_eq!(
        store.migration_report().applied.len(),
        embedded_versions().len() + 1
    );
    assert_eq!(store.migration_report().backup, None);
    assert!(backups(&options.backup_dir).is_empty());
    store.close().await;
}

#[tokio::test]
async fn refuses_a_database_from_a_newer_binary() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());
    let store = Store::open_with(options.clone(), &newer_migrator())
        .await
        .unwrap();
    set(&store, "kept", "yes").await;
    store.close().await;

    let error = Store::open(options.clone()).await.unwrap_err();
    match error {
        StoreError::NewerSchema { applied, known } => {
            assert_eq!(applied, newest_embedded() + 1);
            assert_eq!(known, newest_embedded());
        }
        other => panic!("expected NewerSchema, got {other:?}"),
    }
    assert!(backups(&options.backup_dir).is_empty());

    // The database is untouched: the newer binary still opens it.
    let store = Store::open_with(options, &newer_migrator()).await.unwrap();
    assert!(store.migration_report().applied.is_empty());
    assert_eq!(
        meta::get(store.reader(), "kept").await.unwrap().as_deref(),
        Some("yes")
    );
    store.close().await;
}

#[tokio::test]
async fn refuses_a_changed_migration() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());
    Store::open(options.clone()).await.unwrap().close().await;

    let mut migrations: Vec<Migration> = MIGRATOR.iter().cloned().collect();
    let first = migrations[0].version;
    migrations[0] = Migration::new(
        first,
        migrations[0].description.clone(),
        MigrationType::Simple,
        "CREATE TABLE changed (id INTEGER NOT NULL PRIMARY KEY)".into_sql_str(),
        false,
    );
    let error = Store::open_with(options, &Migrator::with_migrations(migrations))
        .await
        .unwrap_err();
    assert!(
        matches!(error, StoreError::Migrate(MigrateError::VersionMismatch(version)) if version == first),
        "{error:?}"
    );
}

#[tokio::test]
async fn migration_0005_flags_the_tokens_that_were_restricted() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());
    let before: Vec<Migration> = MIGRATOR.iter().filter(|m| m.version < 5).cloned().collect();
    assert_eq!(before.last().unwrap().version, 4);
    Store::open_with(options.clone(), &Migrator::with_migrations(before))
        .await
        .unwrap()
        .close()
        .await;

    // Tokens as the schema of 0004 knew them: one with rows (restricted), one without.
    let mut conn = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(&options.db_path)
            .foreign_keys(false),
    )
    .await
    .unwrap();
    for sql in [
        "INSERT INTO users (id, name, lower_name, email, lower_email, display_name, is_admin, state, \
         created_at, updated_at) VALUES (1, 'a', 'a', 'a@x', 'a@x', 'a', 0, 'active', 0, 0)",
        "INSERT INTO access_tokens (id, user_id, name, lower_name, prefix, token_hash, scopes, read_only, \
         created_at) VALUES (1, 1, 'r', 'r', 'p1', 'h1', 'all', 0, 0), (2, 1, 'o', 'o', 'p2', 'h2', 'all', 0, 0)",
        "INSERT INTO access_token_repositories (token_id, repository_id) VALUES (1, 7), (1, 8)",
    ] {
        sqlx::query(sql).execute(&mut conn).await.unwrap();
    }
    conn.close().await.unwrap();

    let store = Store::open(options).await.unwrap();
    // Later migrations are applied too; this test is about 0005.
    assert_eq!(store.migration_report().applied.first(), Some(&5));
    let flags: Vec<(i64, bool)> = sqlx::query_as("SELECT id, restricted FROM access_tokens ORDER BY id")
        .fetch_all(store.reader())
        .await
        .unwrap();
    assert_eq!(flags, vec![(1, true), (2, false)]);
    store.close().await;
}

#[tokio::test]
async fn migration_0008_keeps_the_visibility_of_repositories() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());
    let before: Vec<Migration> = MIGRATOR.iter().filter(|m| m.version < 8).cloned().collect();
    assert_eq!(before.last().unwrap().version, 7);
    Store::open_with(options.clone(), &Migrator::with_migrations(before))
        .await
        .unwrap()
        .close()
        .await;

    // Repositories as the schema of 0004 knew them: one private, one public.
    let mut conn = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&options.db_path))
        .await
        .unwrap();
    for sql in [
        "INSERT INTO users (id, name, lower_name, email, lower_email, display_name, is_admin, state, \
         created_at, updated_at) VALUES (1, 'a', 'a', 'a@x', 'a@x', 'a', 0, 'active', 0, 0)",
        "INSERT INTO repositories (id, owner_id, name, lower_name, description, is_private, default_branch, \
         object_format, is_empty, git_size, created_at, updated_at) VALUES \
         (1, 1, 'secret', 'secret', '', 1, 'main', 'sha1', 1, 0, 0, 0), \
         (2, 1, 'open', 'open', '', 0, 'main', 'sha1', 1, 0, 0, 0)",
    ] {
        sqlx::query(sql).execute(&mut conn).await.unwrap();
    }
    conn.close().await.unwrap();

    let store = Store::open(options).await.unwrap();
    assert_eq!(store.migration_report().applied.first(), Some(&8));
    let rows: Vec<(i64, String)> = sqlx::query_as("SELECT id, visibility FROM repositories ORDER BY id")
        .fetch_all(store.reader())
        .await
        .unwrap();
    assert_eq!(rows, vec![(1, "private".to_owned()), (2, "public".to_owned())]);
    let has_flag: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('repositories') WHERE name = 'is_private')",
    )
    .fetch_one(store.reader())
    .await
    .unwrap();
    assert!(!has_flag, "is_private is gone");
    let collaborators: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'repository_collaborators')",
    )
    .fetch_one(store.reader())
    .await
    .unwrap();
    assert!(collaborators);
    store.close().await;
}

#[tokio::test]
async fn migration_0012_turns_the_owners_into_the_owners_team() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());
    let before: Vec<Migration> = MIGRATOR.iter().filter(|m| m.version < 12).cloned().collect();
    assert_eq!(before.last().unwrap().version, 11);
    Store::open_with(options.clone(), &Migrator::with_migrations(before))
        .await
        .unwrap()
        .close()
        .await;

    // Two users, an organization with both as owners, and one without owners.
    let mut conn = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&options.db_path))
        .await
        .unwrap();
    for sql in [
        "INSERT INTO users (id, name, lower_name, email, lower_email, display_name, is_admin, state, \
         created_at, updated_at) VALUES (1, 'a', 'a', 'a@x', 'a@x', 'a', 0, 'active', 0, 0), \
         (2, 'b', 'b', 'b@x', 'b@x', 'b', 0, 'active', 0, 0)",
        "INSERT INTO users (id, name, lower_name, email, lower_email, display_name, is_admin, state, \
         created_at, updated_at, kind) VALUES (3, 'org', 'org', '', '', '', 0, 'active', 5, 5, 'organization'), \
         (4, 'empty', 'empty', '', '', '', 0, 'active', 5, 5, 'organization')",
        "INSERT INTO organization_owners (organization_id, user_id, created_at) VALUES (3, 1, 7), (3, 2, 8)",
    ] {
        sqlx::query(sql).execute(&mut conn).await.unwrap();
    }
    conn.close().await.unwrap();

    let store = Store::open(options).await.unwrap();
    assert_eq!(store.migration_report().applied.first(), Some(&12));
    let teams: Vec<(i64, String, String, bool)> = sqlx::query_as(
        "SELECT organization_id, name, role, includes_all_repositories FROM teams ORDER BY organization_id",
    )
    .fetch_all(store.reader())
    .await
    .unwrap();
    assert_eq!(
        teams,
        vec![
            (3, "Owners".to_owned(), "owner".to_owned(), true),
            (4, "Owners".to_owned(), "owner".to_owned(), true)
        ]
    );
    let members: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT t.organization_id, m.user_id FROM team_members m JOIN teams t ON t.id = m.team_id \
         ORDER BY m.user_id",
    )
    .fetch_all(store.reader())
    .await
    .unwrap();
    assert_eq!(members, vec![(3, 1), (3, 2)]);
    let org_members: Vec<(i64, i64, bool)> = sqlx::query_as(
        "SELECT organization_id, user_id, is_public FROM organization_members ORDER BY user_id",
    )
    .fetch_all(store.reader())
    .await
    .unwrap();
    assert_eq!(org_members, vec![(3, 1, false), (3, 2, false)]);
    let old_table: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'organization_owners')",
    )
    .fetch_one(store.reader())
    .await
    .unwrap();
    assert!(!old_table, "organization_owners is gone");
    store.close().await;
}

/// E14.5: a database written by the binary of any earlier milestone (every prefix of the embedded
/// migrations) is upgraded at start, after a copy, with its data kept.
#[tokio::test]
async fn every_earlier_schema_version_upgrades() {
    let all: Vec<Migration> = MIGRATOR.iter().cloned().collect();
    let versions = embedded_versions();
    assert!(
        versions.len() > 10,
        "the history of the earlier milestones is embedded"
    );
    // Every 7th version and the one before the newest keeps the test fast and still crosses each era.
    let mut cut_points: Vec<usize> = (1..versions.len()).step_by(7).collect();
    cut_points.push(versions.len() - 1);
    for cut in cut_points {
        let dir = tempfile::tempdir().unwrap();
        let options = StoreOptions::in_dir(dir.path());
        let old = Migrator::with_migrations(all[..cut].to_vec());
        let store = Store::open_with(options.clone(), &old).await.unwrap();
        set(&store, "kept", "yes").await;
        store.close().await;

        let store = Store::open(options.clone()).await.unwrap();
        let report = store.migration_report();
        assert_eq!(
            report.applied,
            versions[cut..].to_vec(),
            "from schema version {}",
            versions[cut - 1]
        );
        assert_eq!(report.schema_version, newest_embedded());
        let backup = report.backup.clone().expect("a copy before the upgrade");
        assert!(backup.is_file());
        assert_eq!(
            meta::get(store.reader(), "kept").await.unwrap().as_deref(),
            Some("yes"),
            "data survives the upgrade from {}",
            versions[cut - 1]
        );
        store.close().await;
    }
}

/// The newest migration each milestone tag contained (`scripts/upgrade-check.sh --update` writes the table).
const MILESTONE_SCHEMAS: &str = include_str!("../../tests/milestone-schemas.txt");

/// E24.11: the database of every tagged milestone upgrades to the current schema. A database with exactly the
/// migrations of the tag is made with the migrator's own machinery, closed, and opened with the current one:
/// it must copy the file first, apply the rest, keep the data, and leave a consistent database.
#[tokio::test]
async fn upgrades_from_every_tagged_milestone() {
    let rows: Vec<(&str, i64)> = MILESTONE_SCHEMAS
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let (tag, version) = l.split_once(' ').expect("tag and version");
            (tag, version.trim().parse().expect("a number"))
        })
        .collect();
    assert!(rows.len() >= 40, "the table lists the tagged milestones");
    let all = embedded_versions();
    for (tag, version) in rows {
        assert!(
            all.contains(&version),
            "{tag}: migration {version} is not embedded any more"
        );
        let old: Vec<Migration> = MIGRATOR
            .iter()
            .filter(|m| m.version <= version)
            .cloned()
            .collect();
        let dir = tempfile::tempdir().unwrap();
        let options = StoreOptions::in_dir(dir.path());
        let store = Store::open_with(options.clone(), &Migrator::with_migrations(old))
            .await
            .unwrap_or_else(|e| panic!("{tag}: the old schema does not build: {e}"));
        assert_eq!(store.migration_report().schema_version, version, "{tag}");
        set(&store, "kept", tag).await;
        store.close().await;

        let store = Store::open(options.clone())
            .await
            .unwrap_or_else(|e| panic!("{tag}: the upgrade fails: {e}"));
        let report = store.migration_report().clone();
        let expected: Vec<i64> = all.iter().copied().filter(|v| *v > version).collect();
        assert_eq!(report.applied, expected, "{tag}");
        assert_eq!(report.schema_version, newest_embedded(), "{tag}");
        if expected.is_empty() {
            assert!(
                report.backup.is_none(),
                "{tag}: nothing to apply, nothing to copy"
            );
        } else {
            assert_eq!(
                backups(&options.backup_dir).len(),
                1,
                "{tag}: one copy before migrating"
            );
        }
        assert_eq!(
            meta::get(store.reader(), "kept").await.unwrap().as_deref(),
            Some(tag),
            "{tag}"
        );
        let mut tx = store.read().await.unwrap();
        let broken: Vec<(String,)> = sqlx::query_as("SELECT \"table\" FROM pragma_foreign_key_check")
            .fetch_all(&mut tx)
            .await
            .unwrap();
        assert!(
            broken.is_empty(),
            "{tag}: foreign keys broken after the upgrade: {broken:?}"
        );
        let integrity: String = sqlx::query_scalar("SELECT integrity_check FROM pragma_integrity_check")
            .fetch_one(&mut tx)
            .await
            .unwrap();
        assert_eq!(integrity, "ok", "{tag}");
        tx.finish().await.unwrap();
        store.close().await;
    }
}

#[tokio::test]
async fn a_first_start_replaces_a_leftover_scratch_file_and_ends_in_wal_mode() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::in_dir(dir.path());
    // What a first start that died before the rename leaves behind.
    let scratch = dir.path().join("ferabido-cove.db.new");
    std::fs::write(&scratch, b"half written").unwrap();
    std::fs::write(dir.path().join("ferabido-cove.db.new-journal"), b"junk").unwrap();

    let store = Store::open(options.clone()).await.unwrap();
    assert_eq!(store.migration_report().applied, embedded_versions());
    assert!(!scratch.exists());
    assert!(!dir.path().join("ferabido-cove.db.new-journal").exists());
    assert!(!dir.path().join("ferabido-cove.db.new-wal").exists());
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(store.reader())
        .await
        .unwrap();
    assert_eq!(mode, "wal");
    store.close().await;

    // The second start finds everything applied.
    let store = Store::open(options).await.unwrap();
    assert!(store.migration_report().applied.is_empty());
    store.close().await;
}
