//! Archive downloads (E15.3): content, cache, size cap, access.

use std::io::Read;

use futures_core::Stream;

use super::releases::seed_repo;
use super::repos::{Fixture, user};
use crate::archives::{self, ArchiveFormat, ArchivePolicy, GetArchive};
use crate::attachments::AttachmentPolicy;
use crate::repos::{RepoRef, Visibility};
use crate::{Actor, Error};

async fn bytes(download: archives::ArchiveDownload) -> Vec<u8> {
    let mut stream = Box::pin(download.into_stream());
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        out.extend(chunk.unwrap());
    }
    out
}

#[tokio::test]
async fn an_archive_has_the_tree_and_the_second_download_comes_from_the_cache() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    seed_repo(&f, &alice, repo.id).await;
    let get = || GetArchive::download(RepoRef::Id(repo.id), "main", ArchiveFormat::TarGz);

    let first = archives::open_archive(f.ctx(), &Actor::Anonymous, get())
        .await
        .unwrap();
    assert!(!first.cached);
    assert_eq!(first.file_name, "demo-main.tar.gz");
    let data = bytes(first).await;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(&data[..]));
    let mut names = Vec::new();
    for entry in tar.entries().unwrap() {
        let mut entry = entry.unwrap();
        let name = entry.path().unwrap().to_string_lossy().into_owned();
        if name.ends_with("a.txt") {
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            assert_eq!(text, "a\n");
        }
        names.push(name);
    }
    assert!(names.iter().any(|n| n == "demo-main/a.txt"), "{names:?}");

    let second = archives::open_archive(f.ctx(), &Actor::Anonymous, get())
        .await
        .unwrap();
    assert!(second.cached);
    assert_eq!(bytes(second).await, data);
}

#[tokio::test]
async fn the_size_cap_and_access_are_enforced() {
    let small = ArchivePolicy {
        max_archive_bytes: 10,
        ..ArchivePolicy::default()
    };
    let f = Fixture::with_files(AttachmentPolicy::default(), small).await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Private).await;
    seed_repo(&f, &alice, repo.id).await;
    let get = || GetArchive::download(RepoRef::Id(repo.id), "main", ArchiveFormat::Zip);
    let big = archives::open_archive(f.ctx(), &alice, get()).await;
    assert!(matches!(big, Err(Error::Conflict { .. })), "{big:?}");
    let hidden = archives::open_archive(f.ctx(), &user(f.bob, false), get()).await;
    assert!(matches!(hidden, Err(Error::NotFound)), "{hidden:?}");
}
