//! Alpine: uploads, APKINDEX, downloads.

use std::io::Read;

use crate::formats::*;

fn index_text(gz: &[u8]) -> String {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(gz));
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        if entry.path().unwrap().to_str() == Some("APKINDEX") {
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            return text;
        }
    }
    panic!("no APKINDEX in the archive");
}

#[tokio::test]
async fn alpine_packages_are_uploaded_indexed_and_downloaded() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/alpine/v3.20/main";
    let hello = apk("hello", "1.0-r0", "x86_64");
    let noarch = apk("docs", "2.1-r1", "noarch");

    put(&server, "bob", base, hello.clone()).await.assert_status(403);
    put(&server, "alice", base, hello.clone())
        .await
        .assert_status(201);
    put(&server, "alice", base, hello.clone())
        .await
        .assert_status(409);
    put(&server, "alice", base, noarch.clone())
        .await
        .assert_status(201);
    put(&server, "alice", base, "junk").await.assert_status(400);

    let index = client
        .get(&format!("{base}/x86_64/APKINDEX.tar.gz"))
        .await
        .expect_status(200);
    let text = index_text(index.body());
    assert!(text.contains("P:hello\nV:1.0-r0\nA:x86_64\n"), "{text}");
    assert!(text.contains(&format!("S:{}\n", hello.len())));
    assert!(text.contains("I:1234\nT:A test package\nU:https://example.com\nL:MIT\no:hello\n"));
    assert!(text.contains("D:so:libc.musl-x86_64.so.1\n"));
    // The checksum of the control stream: Q1 and the Base64 of a SHA-1.
    let checksum = text.lines().find(|l| l.starts_with("C:Q1")).unwrap();
    assert_eq!(checksum.len(), "C:Q1".len() + 28);
    // `noarch` packages are in the index of every architecture.
    assert!(text.contains("P:docs\n"));
    let other = index_text(
        client
            .get(&format!("{base}/aarch64/APKINDEX.tar.gz"))
            .await
            .body(),
    );
    assert!(other.contains("P:docs\n") && !other.contains("P:hello"));
    client
        .get("/api/packages/alice/alpine/v3.20/community/x86_64/APKINDEX.tar.gz")
        .await
        .assert_status(404);

    let got = client
        .get(&format!("{base}/x86_64/hello-1.0-r0.apk"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), hello.as_slice());
    client
        .get(&format!("{base}/x86_64/docs-2.1-r1.apk"))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/x86_64/missing-1.apk"))
        .await
        .assert_status(404);
    delete(&server, "alice", &format!("{base}/x86_64/hello-1.0-r0.apk"))
        .await
        .assert_status(204);
    client
        .get(&format!("{base}/x86_64/hello-1.0-r0.apk"))
        .await
        .assert_status(404);
}
