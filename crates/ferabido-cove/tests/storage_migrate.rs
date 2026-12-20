//! `ferabido-cove storage migrate` between object stores. The S3 case is opt-in (`COVE_TEST_S3_URL`, see
//! `scripts/test-s3.sh`).

use cove_core::attachments::{LocalObjectStore, ObjectStore};
use ferabido_cove::storage_migrate::{MigrateOptions, migrate};
use sha2::{Digest, Sha256};

fn key_of(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

async fn add(store: &dyn ObjectStore, data: &[u8]) -> String {
    let key = key_of(data);
    let path = store.staging_path();
    tokio::fs::create_dir_all(path.parent().unwrap()).await.unwrap();
    tokio::fs::write(&path, data).await.unwrap();
    store.put(&key, &path).await.unwrap();
    key
}

async fn read(store: &dyn ObjectStore, key: &str) -> Vec<u8> {
    let mut out = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut store.open(key).await.unwrap(), &mut out)
        .await
        .unwrap();
    out
}

#[tokio::test]
async fn copies_verifies_and_skips_what_is_there() {
    let dir = tempfile::tempdir().unwrap();
    let from = LocalObjectStore::new(dir.path().join("a"));
    let to = LocalObjectStore::new(dir.path().join("b"));
    let mut keys = Vec::new();
    for i in 0..20 {
        keys.push(add(&from, format!("object {i}").as_bytes()).await);
    }

    let dry = migrate(
        &from,
        &to,
        MigrateOptions {
            dry_run: true,
            delete_source: false,
        },
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!((dry.seen, dry.copied), (20, 20));
    assert!(
        to.list_shard(&keys[0][..2]).await.unwrap().is_empty(),
        "a dry run writes nothing"
    );

    let report = migrate(&from, &to, MigrateOptions::default(), |_| {})
        .await
        .unwrap();
    assert_eq!((report.seen, report.copied, report.skipped), (20, 20, 0));
    for key in &keys {
        assert_eq!(read(&to, key).await, read(&from, key).await);
    }

    let again = migrate(&from, &to, MigrateOptions::default(), |_| {})
        .await
        .unwrap();
    assert_eq!(
        (again.copied, again.skipped),
        (0, 20),
        "a second run copies nothing"
    );

    let moved = migrate(
        &from,
        &to,
        MigrateOptions {
            dry_run: false,
            delete_source: true,
        },
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(moved.deleted, 20);
    assert!(from.open(&keys[0]).await.is_err());
}

#[tokio::test]
async fn an_object_that_does_not_match_its_key_is_reported_and_not_copied() {
    let dir = tempfile::tempdir().unwrap();
    let from = LocalObjectStore::new(dir.path().join("a"));
    let to = LocalObjectStore::new(dir.path().join("b"));
    let good = add(&from, b"good").await;
    // Corrupt an object in place (the bit rot the check is for).
    let bad = key_of(b"bad");
    let path = from.staging_path();
    tokio::fs::create_dir_all(path.parent().unwrap()).await.unwrap();
    tokio::fs::write(&path, b"not bad").await.unwrap();
    from.put(&bad, &path).await.unwrap();

    let report = migrate(
        &from,
        &to,
        MigrateOptions {
            dry_run: false,
            delete_source: true,
        },
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(report.copied, 1);
    assert_eq!(report.corrupt, vec![bad.clone()]);
    assert!(to.open(&bad).await.is_err());
    assert_eq!(read(&to, &good).await, b"good");
    assert!(
        from.open(&bad).await.is_ok(),
        "a corrupt object is never deleted from the source"
    );
}

#[tokio::test]
async fn local_to_s3_and_back() {
    let Ok(url) = std::env::var("COVE_TEST_S3_URL") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let local = LocalObjectStore::new(dir.path().join("local"));
    let mut config = cove_s3::S3Config::new(url, "us-east-1", "cove-test", "covetest", "covetest-secret");
    config.prefix = "migrate-test/".into();
    config.multipart_threshold = 5 * 1024 * 1024;
    config.part_size = 5 * 1024 * 1024;
    let s3 = cove_s3::S3ObjectStore::new(config, dir.path().join("staging")).unwrap();
    s3.client().ensure_bucket().await.unwrap();

    let big: Vec<u8> = (0..(6 * 1024 * 1024)).map(|i| (i % 253) as u8).collect();
    let k1 = add(&local, b"small one").await;
    let k2 = add(&local, &big).await;

    let up = migrate(&local, &s3, MigrateOptions::default(), |_| {})
        .await
        .unwrap();
    assert_eq!((up.copied, up.corrupt.len()), (2, 0));
    assert_eq!(read(&s3, &k1).await, b"small one");
    assert_eq!(read(&s3, &k2).await, big);

    let other = LocalObjectStore::new(dir.path().join("restored"));
    let down = migrate(&s3, &other, MigrateOptions::default(), |_| {})
        .await
        .unwrap();
    assert_eq!((down.copied, down.corrupt.len()), (2, 0));
    assert_eq!(read(&other, &k2).await, big);

    for key in [&k1, &k2] {
        s3.delete(key).await.unwrap();
    }
}
