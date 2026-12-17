//! The S3 back end against a real S3-compatible server. Opt-in: set `COVE_TEST_S3_URL` (for example
//! `http://127.0.0.1:19000`), `COVE_TEST_S3_ACCESS_KEY` and `COVE_TEST_S3_SECRET_KEY`; without the URL every
//! test returns at once. `scripts/test-s3.sh` starts a MinIO container and runs them.

use std::time::{Duration, SystemTime};

use cove_core::attachments::ObjectStore;
use cove_s3::{S3Client, S3Config, S3ObjectStore};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

fn config(bucket: &str, prefix: &str) -> Option<S3Config> {
    let url = std::env::var("COVE_TEST_S3_URL").ok()?;
    let mut config = S3Config::new(
        url,
        "us-east-1",
        bucket,
        std::env::var("COVE_TEST_S3_ACCESS_KEY").unwrap_or_else(|_| "covetest".into()),
        std::env::var("COVE_TEST_S3_SECRET_KEY").unwrap_or_else(|_| "covetest-secret".into()),
    );
    config.prefix = prefix.to_owned();
    Some(config)
}

fn key_of(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

async fn store(prefix: &str, staging: &std::path::Path) -> Option<S3ObjectStore> {
    let config = config("cove-test", prefix)?;
    let store = S3ObjectStore::new(config, staging).unwrap();
    store.client().ensure_bucket().await.unwrap();
    Some(store)
}

async fn stage(store: &S3ObjectStore, data: &[u8]) -> std::path::PathBuf {
    let path = store.staging_path();
    tokio::fs::create_dir_all(path.parent().unwrap()).await.unwrap();
    tokio::fs::write(&path, data).await.unwrap();
    path
}

async fn read_all(store: &S3ObjectStore, key: &str) -> Vec<u8> {
    let mut reader = store.open(key).await.unwrap();
    let mut out = Vec::new();
    reader.read_to_end(&mut out).await.unwrap();
    out
}

#[tokio::test]
async fn put_open_list_delete() {
    let dir = tempfile::tempdir().unwrap();
    let Some(store) = store("t1/", dir.path()).await else {
        return;
    };
    let data = b"hello object store".to_vec();
    let key = key_of(&data);

    let path = stage(&store, &data).await;
    store.put(&key, &path).await.unwrap();
    assert!(!path.exists(), "the staged file is gone");
    assert_eq!(read_all(&store, &key).await, data);

    let listed = store.list_shard(&key[..2]).await.unwrap();
    let entry = listed.iter().find(|o| o.key == key).expect("listed");
    assert_eq!(entry.size, data.len() as u64);
    assert!(entry.modified > SystemTime::now() - Duration::from_secs(600));

    // The same content again: the object is kept, its time renewed, the file removed.
    let before = entry.modified;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let path = stage(&store, &data).await;
    store.put(&key, &path).await.unwrap();
    assert!(!path.exists());
    let after = store
        .list_shard(&key[..2])
        .await
        .unwrap()
        .into_iter()
        .find(|o| o.key == key)
        .unwrap();
    assert!(after.modified > before, "second upload refreshed the time");

    assert!(store.delete(&key).await.unwrap());
    assert!(!store.delete(&key).await.unwrap());
    let error = store.open(&key).await.err().expect("gone");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert!(store.open("not-a-key").await.is_err());
}

#[tokio::test]
async fn prefixes_do_not_see_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let Some(a) = store("pa/", dir.path()).await else {
        return;
    };
    let b = store("pb/", dir.path()).await.unwrap();
    let data = b"only in a".to_vec();
    let key = key_of(&data);
    let path = stage(&a, &data).await;
    a.put(&key, &path).await.unwrap();
    assert!(
        b.list_shard(&key[..2])
            .await
            .unwrap()
            .iter()
            .all(|o| o.key != key)
    );
    assert!(b.open(&key).await.is_err());
    a.delete(&key).await.unwrap();
}

#[tokio::test]
async fn large_files_go_up_in_parts() {
    let dir = tempfile::tempdir().unwrap();
    let Some(config) = config("cove-test", "multi/") else {
        return;
    };
    let mut config = config;
    config.multipart_threshold = 5 * 1024 * 1024;
    config.part_size = 5 * 1024 * 1024;
    let store = S3ObjectStore::new(config, dir.path()).unwrap();
    store.client().ensure_bucket().await.unwrap();
    let data: Vec<u8> = (0..(11 * 1024 * 1024 + 17)).map(|i| (i % 251) as u8).collect();
    let key = key_of(&data);
    let path = stage(&store, &data).await;
    store.put(&key, &path).await.unwrap();
    assert_eq!(read_all(&store, &key).await, data);
    let listed = store.list_shard(&key[..2]).await.unwrap();
    assert_eq!(
        listed.iter().find(|o| o.key == key).unwrap().size,
        data.len() as u64
    );
    store.delete(&key).await.unwrap();
}

#[tokio::test]
async fn presigned_urls_download_without_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let Some(store) = store("sign/", dir.path()).await else {
        return;
    };
    let data = b"download me".to_vec();
    let key = key_of(&data);
    let path = stage(&store, &data).await;
    store.put(&key, &path).await.unwrap();

    let url = store
        .presign_download(&key, Duration::from_secs(60), Some("my file.txt"))
        .unwrap();
    let http = reqwest::Client::new();
    let response = http.get(&url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let disposition = response.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(disposition.contains("my_file.txt"), "{disposition}");
    assert_eq!(response.bytes().await.unwrap().as_ref(), data.as_slice());

    // Tampering with the signature, or asking for another object, fails.
    let bad = url.replace("X-Amz-Signature=", "X-Amz-Signature=00");
    assert_eq!(http.get(&bad).send().await.unwrap().status(), 403);
    store.delete(&key).await.unwrap();
}

#[tokio::test]
async fn wrong_credentials_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut config) = config("cove-test", "") else {
        return;
    };
    config.secret_key = "wrong".into();
    let client = S3Client::new(config).unwrap();
    let error = client.head("whatever").await.expect_err("refused");
    assert!(
        error.to_string().contains("403") || error.to_string().contains("HEAD"),
        "{error}"
    );
    drop(dir);
}

#[tokio::test]
async fn staging_is_purged_by_age() {
    let dir = tempfile::tempdir().unwrap();
    let Some(store) = store("purge/", dir.path()).await else {
        return;
    };
    let path = stage(&store, b"unfinished").await;
    assert_eq!(
        store
            .purge_staging(SystemTime::now() - Duration::from_secs(3600))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .purge_staging(SystemTime::now() + Duration::from_secs(5))
            .await
            .unwrap(),
        1
    );
    assert!(!path.exists());
}
