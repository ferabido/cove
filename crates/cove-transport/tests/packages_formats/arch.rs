//! Arch: package upload, the pacman databases, downloads, delete.

use std::io::{Read, Write};

use crate::formats::*;

fn package(name: &str, version: &str, arch: &str, compress: bool) -> Vec<u8> {
    let info = format!(
        "pkgname = {name}\npkgbase = {name}\npkgver = {version}\npkgdesc = A test package\nurl = https://example.com\nbuilddate = 1700000000\npackager = Alice\nsize = 1234\narch = {arch}\nlicense = MIT\ndepend = glibc\noptdepend = bash: scripts\n"
    );
    let mut tar = tar::Builder::new(Vec::new());
    for (n, data) in [
        (".PKGINFO", info.as_bytes()),
        ("usr/bin/hello", b"#!/bin/sh\n".as_slice()),
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o755);
        h.set_cksum();
        tar.append_data(&mut h, n, data).unwrap();
    }
    let raw = tar.into_inner().unwrap();
    if compress {
        zstd::stream::encode_all(&raw[..], 1).unwrap()
    } else {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(&raw).unwrap();
        e.finish().unwrap()
    }
}

fn entries(gz: &[u8]) -> Vec<(String, String)> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(gz));
    let mut out = Vec::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let path = entry.path().unwrap().to_string_lossy().into_owned();
        let mut text = String::new();
        if entry.header().entry_type().is_file() {
            entry.read_to_string(&mut text).unwrap();
        }
        out.push((path, text));
    }
    out
}

#[tokio::test]
async fn arch_packages_are_uploaded_listed_and_downloaded() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/arch/extra";
    let hello = package("hello", "1.0-1", "x86_64", true);
    let docs = package("docs", "2:3.1-2", "any", false);

    put(&server, "bob", base, hello.clone()).await.assert_status(403);
    put(&server, "alice", base, hello.clone())
        .await
        .assert_status(201);
    put(&server, "alice", base, hello.clone())
        .await
        .assert_status(409);
    put(&server, "alice", base, docs.clone()).await.assert_status(201);
    put(&server, "alice", base, "junk").await.assert_status(400);
    // A newer version replaces the older one in the database.
    put(&server, "alice", base, package("hello", "1.1-1", "x86_64", true))
        .await
        .assert_status(201);

    let db = client
        .get(&format!("{base}/x86_64/alice.db"))
        .await
        .expect_status(200);
    let list = entries(db.body());
    let desc = |name: &str| list.iter().find(|(p, _)| p == name).map(|(_, t)| t.clone());
    assert!(list.iter().any(|(p, _)| p == "hello-1.1-1/"));
    assert!(
        desc("hello-1.0-1/desc").is_none(),
        "only the newest version is listed"
    );
    let hello_desc = desc("hello-1.1-1/desc").unwrap();
    assert!(
        hello_desc.starts_with("%FILENAME%\nhello-1.1-1-x86_64.pkg.tar.zst\n\n%NAME%\nhello\n"),
        "{hello_desc}"
    );
    assert!(hello_desc.contains("%DEPENDS%\nglibc\n"));
    assert!(hello_desc.contains("%OPTDEPENDS%\nbash: scripts\n"));
    assert!(hello_desc.contains("%SHA256SUM%\n") && hello_desc.contains("%MD5SUM%\n"));
    // `any` packages are in every architecture; a gzip package keeps its extension.
    let other = entries(
        client
            .get(&format!("{base}/aarch64/alice.db.tar.gz"))
            .await
            .body(),
    );
    assert!(
        other
            .iter()
            .any(|(p, t)| p == "docs-2:3.1-2/desc" && t.contains("docs-2:3.1-2-any.pkg.tar.gz"))
    );
    assert!(!other.iter().any(|(p, _)| p.starts_with("hello")));
    let files = entries(client.get(&format!("{base}/x86_64/alice.files")).await.body());
    let hello_files = files.iter().find(|(p, _)| p == "hello-1.1-1/files").unwrap();
    assert_eq!(hello_files.1, "%FILES%\nusr/bin/hello\n");
    client
        .get("/api/packages/alice/arch/other/x86_64/alice.db")
        .await
        .assert_status(404);

    let got = client
        .get(&format!("{base}/x86_64/hello-1.0-1-x86_64.pkg.tar.zst"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), hello.as_slice());
    client
        .get(&format!("{base}/aarch64/docs-2:3.1-2-any.pkg.tar.gz"))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/x86_64/hello-1.0-1-x86_64.pkg.tar.zst.sig"))
        .await
        .assert_status(404);
    delete(&server, "bob", &format!("{base}/hello/1.0-1/x86_64"))
        .await
        .assert_status(403);
    delete(&server, "alice", &format!("{base}/hello/1.0-1/x86_64"))
        .await
        .assert_status(204);
    client
        .get(&format!("{base}/x86_64/hello-1.0-1-x86_64.pkg.tar.zst"))
        .await
        .assert_status(404);
}
