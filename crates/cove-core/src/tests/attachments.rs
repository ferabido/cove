//! Attachment storage (E15.1): limits, deduplication, cleanup and access.

use std::time::Duration;

use futures_core::Stream;

use super::repos::{Fixture, user};
use crate::attachments::{self, AttachmentPolicy, BeginUpload, UploadFor};
use crate::repos::{RepoRef, Visibility};
use crate::{Actor, Error};

fn input(repo: crate::RepoId, name: &str) -> BeginUpload {
    BeginUpload {
        repo: RepoRef::Id(repo),
        purpose: UploadFor::Issues,
        name: name.into(),
        content_type: None,
    }
}

async fn read_all(download: attachments::AttachmentDownload) -> Vec<u8> {
    let mut stream = Box::pin(download.into_stream());
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        out.extend(chunk.unwrap());
    }
    out
}

fn small_policy(max: u64) -> AttachmentPolicy {
    AttachmentPolicy {
        max_issue_file_bytes: max,
        ..AttachmentPolicy::default()
    }
}

#[tokio::test]
async fn upload_and_download_round_trip_with_deduplication() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let a = attachments::upload_bytes(f.ctx(), &alice, input(repo.id, "a.txt"), b"hello")
        .await
        .unwrap();
    let b = attachments::upload_bytes(f.ctx(), &alice, input(repo.id, "b.txt"), b"hello")
        .await
        .unwrap();
    assert_ne!(a.uuid, b.uuid);
    assert_eq!(a.size, 5);
    let download = attachments::download_attachment(f.ctx(), &alice, &a.uuid, false)
        .await
        .unwrap();
    assert_eq!(read_all(download).await, b"hello");
    // Two rows, one object.
    let mut objects = 0;
    let dir = f.ctx().data_dir().join("attachments");
    for shard in std::fs::read_dir(&dir).unwrap().flatten() {
        if shard.file_name().len() == 2 {
            objects += std::fs::read_dir(shard.path()).unwrap().count();
        }
    }
    assert_eq!(objects, 1);
}

#[tokio::test]
async fn the_size_limit_and_the_type_list_are_enforced() {
    let f = Fixture::with_files(small_policy(10), crate::archives::ArchivePolicy::default()).await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let big = attachments::upload_bytes(f.ctx(), &alice, input(repo.id, "big.txt"), &[b'x'; 11]).await;
    assert!(matches!(big, Err(Error::Invalid { .. })), "{big:?}");
    let bad = attachments::upload_bytes(f.ctx(), &alice, input(repo.id, "run.exe"), b"MZ").await;
    assert!(matches!(bad, Err(Error::Invalid { .. })), "{bad:?}");
    attachments::upload_bytes(f.ctx(), &alice, input(repo.id, "ok.txt"), b"fine")
        .await
        .unwrap();
}

#[tokio::test]
async fn private_repository_files_are_not_found_for_others() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "secret", Visibility::Private).await;
    let a = attachments::upload_bytes(f.ctx(), &alice, input(repo.id, "a.txt"), b"x")
        .await
        .unwrap();
    assert!(matches!(
        attachments::get_attachment(f.ctx(), &bob, &a.uuid).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        attachments::download_attachment(f.ctx(), &Actor::Anonymous, &a.uuid, false).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        attachments::upload_bytes(f.ctx(), &bob, input(repo.id, "b.txt"), b"x").await,
        Err(Error::NotFound)
    ));
}

#[tokio::test]
async fn cleanup_removes_stale_rows_and_orphan_objects() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let a = attachments::upload_bytes(f.ctx(), &alice, input(repo.id, "a.txt"), b"hello")
        .await
        .unwrap();
    // Too young: nothing happens.
    let none = attachments::cleanup_attachments(f.ctx(), &Actor::System)
        .await
        .unwrap();
    assert_eq!(none.rows, 0);
    f.t.clock.advance(Duration::from_secs(3 * 24 * 3600));
    let report = attachments::cleanup_older_than(
        f.ctx(),
        &Actor::System,
        Duration::from_secs(24 * 3600),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert_eq!(report.rows, 1);
    assert_eq!(report.objects, 1);
    assert!(matches!(
        attachments::get_attachment(f.ctx(), &alice, &a.uuid).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        attachments::cleanup_attachments(f.ctx(), &alice).await,
        Err(Error::Forbidden)
    ));
}
