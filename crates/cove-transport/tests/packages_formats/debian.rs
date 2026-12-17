//! Debian: uploads, the pool, Release and Packages indexes.

use crate::formats::*;

#[tokio::test]
async fn debian_packages_are_uploaded_indexed_and_downloaded() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/debian";
    // The control archive of a package comes in the three formats dpkg writes.
    let hello = deb("hello", "1:2.10-1", "amd64", "xz");
    let tool = deb("tool", "1.0", "all", "zst");
    let old = deb("hello", "2.9-1", "amd64", "gz");

    put(
        &server,
        "bob",
        &format!("{base}/pool/bookworm/main/upload"),
        hello.clone(),
    )
    .await
    .assert_status(403);
    put(
        &server,
        "alice",
        &format!("{base}/pool/bookworm/main/upload"),
        hello.clone(),
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/pool/bookworm/main/upload"),
        hello.clone(),
    )
    .await
    .assert_status(409);
    put(
        &server,
        "alice",
        &format!("{base}/pool/bookworm/main/upload"),
        tool.clone(),
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/pool/bookworm/main/upload"),
        old,
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/pool/bookworm/main/upload"),
        "not a deb",
    )
    .await
    .assert_status(400);
    put(
        &server,
        "alice",
        &format!("{base}/pool/book worm/main/upload"),
        hello.clone(),
    )
    .await
    .assert_status(400);
    // The same package in another distribution is its own file.
    put(
        &server,
        "alice",
        &format!("{base}/pool/sid/main/upload"),
        hello.clone(),
    )
    .await
    .assert_status(201);

    // Packages: newest first, `all` packages in every architecture, hashes of the file.
    let packages = client
        .get(&format!("{base}/dists/bookworm/main/binary-amd64/Packages"))
        .await
        .expect_status(200)
        .text();
    assert!(
        packages.contains("Package: hello\nVersion: 1:2.10-1\nArchitecture: amd64\n"),
        "{packages}"
    );
    assert!(packages.contains("Description: A test package\n with a long description\n"));
    assert!(packages.contains("Filename: pool/bookworm/main/hello_2.10-1_amd64.deb\n"));
    assert!(packages.contains(&format!("SHA256: {}\n", sha256_hex(&hello))));
    assert!(packages.contains(&format!("Size: {}\n", hello.len())));
    assert!(packages.contains("Package: tool\n"));
    assert!(packages.find("2.10-1").unwrap() < packages.find("2.9-1").unwrap());
    let other = client
        .get(&format!("{base}/dists/bookworm/main/binary-arm64/Packages"))
        .await
        .expect_status(200)
        .text();
    assert!(other.contains("Package: tool\n") && !other.contains("Package: hello"));
    let gz = client
        .get(&format!("{base}/dists/bookworm/main/binary-amd64/Packages.gz"))
        .await
        .expect_status(200);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(gz.body()), &mut text).unwrap();
    assert_eq!(text, packages);

    // Release lists the indexes with the digests of exactly these bytes.
    let release = client
        .get(&format!("{base}/dists/bookworm/Release"))
        .await
        .expect_status(200)
        .text();
    assert!(release.contains("Suite: bookworm\n") && release.contains("Components: main\n"));
    assert!(release.contains("Architectures: amd64\n"));
    assert!(release.contains(&format!(" {} ", sha256_hex(packages.as_bytes()))));
    assert!(release.contains(&format!(" {} ", sha256_hex(gz.body()))));
    assert!(release.contains("main/binary-amd64/Packages.gz"));
    client
        .get(&format!("{base}/dists/nothing/Release"))
        .await
        .assert_status(404);
    client
        .get(&format!("{base}/dists/bookworm/InRelease"))
        .await
        .assert_status(404);

    // The pool; epochs are not part of the file name.
    let got = client
        .get(&format!("{base}/pool/bookworm/main/hello_2.10-1_amd64.deb"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), hello.as_slice());
    client
        .get(&format!("{base}/pool/sid/main/hello_2.10-1_amd64.deb"))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/pool/bookworm/contrib/hello_2.10-1_amd64.deb"))
        .await
        .assert_status(404);

    delete(
        &server,
        "bob",
        &format!("{base}/pool/bookworm/main/hello/1:2.10-1/amd64"),
    )
    .await
    .assert_status(403);
    delete(
        &server,
        "alice",
        &format!("{base}/pool/bookworm/main/hello/1:2.10-1/amd64"),
    )
    .await
    .assert_status(204);
    client
        .get(&format!("{base}/pool/bookworm/main/hello_2.10-1_amd64.deb"))
        .await
        .assert_status(404);
    client
        .get(&format!("{base}/pool/sid/main/hello_2.10-1_amd64.deb"))
        .await
        .assert_status(200);
}
