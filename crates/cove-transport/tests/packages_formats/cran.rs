//! CRAN: source and binary uploads and the PACKAGES indexes, replayed the way `install.packages()` and
//! `curl --upload-file` talk to the repository. R itself is not installed in the test environment.

use crate::formats::*;

fn description(name: &str, version: &str) -> String {
    format!(
        "Package: {name}\nVersion: {version}\nTitle: A Test\nDescription: Does things\n    over two lines.\nDepends: R (>= 3.5)\nImports: methods, stats\nLicense: MIT + file LICENSE\nNeedsCompilation: no\nMD5sum: ignored\n"
    )
}

fn source(name: &str, version: &str) -> Vec<u8> {
    tar_gz(&[
        (
            &format!("{name}/DESCRIPTION"),
            description(name, version).as_bytes(),
        ),
        (&format!("{name}/R/code.R"), b"f <- function() 1\n"),
    ])
}

#[tokio::test]
async fn cran_repository_serves_source_and_binary_packages() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/cran";
    let v1 = source("tidytest", "1.0.0");

    put(&server, "bob", &format!("{base}/src"), v1.clone())
        .await
        .assert_status(403);
    put(&server, "alice", &format!("{base}/src"), v1.clone())
        .await
        .assert_status(201);
    put(&server, "alice", &format!("{base}/src"), v1.clone())
        .await
        .assert_status(409);
    put(&server, "alice", &format!("{base}/src"), "junk")
        .await
        .assert_status(400);
    put(
        &server,
        "alice",
        &format!("{base}/src"),
        source("tidytest", "1.2-0"),
    )
    .await
    .assert_status(201);
    put(&server, "alice", &format!("{base}/src"), source("other", "0.1"))
        .await
        .assert_status(201);
    put(&server, "alice", &format!("{base}/src"), source("bad", "1"))
        .await
        .assert_status(400);

    // The index lists the newest version of each package, with the MD5 of the file.
    let index = client
        .get(&format!("{base}/src/contrib/PACKAGES"))
        .await
        .expect_status(200)
        .text();
    let paragraphs: Vec<&str> = index.split("\n\n").collect();
    assert_eq!(paragraphs.len(), 2, "{index}");
    assert!(paragraphs[0].starts_with("Package: other\nVersion: 0.1\n"));
    assert!(paragraphs[1].starts_with("Package: tidytest\nVersion: 1.2-0\n"));
    assert!(paragraphs[1].contains("Depends: R (>= 3.5)\nImports: methods, stats\n"));
    assert!(paragraphs[1].contains("License: MIT + file LICENSE\nNeedsCompilation: no\nMD5sum: "));
    assert!(!paragraphs[1].contains("ignored"));
    let gz = client
        .get(&format!("{base}/src/contrib/PACKAGES.gz"))
        .await
        .expect_status(200);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(gz.body()), &mut text).unwrap();
    assert_eq!(text, index);

    // Every version stays downloadable by its file name.
    let got = client
        .get(&format!("{base}/src/contrib/tidytest_1.0.0.tar.gz"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), v1.as_slice());
    client
        .get(&format!("{base}/src/contrib/tidytest_9.9.tar.gz"))
        .await
        .assert_status(404);

    // Binaries: a Windows zip and a macOS tgz for R 4.3, listed in their own directories.
    let win = zip(&[
        (
            "tidytest/DESCRIPTION",
            description("tidytest", "1.2-0").as_bytes(),
        ),
        ("tidytest/R/tidytest.rdb", b"binary"),
    ]);
    put(&server, "alice", &format!("{base}/bin"), win.clone())
        .await
        .assert_status(400);
    put(
        &server,
        "alice",
        &format!("{base}/bin?platform=linux&rversion=4.3"),
        win.clone(),
    )
    .await
    .assert_status(400);
    put(
        &server,
        "alice",
        &format!("{base}/bin?platform=windows&rversion=4.3"),
        win.clone(),
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/bin?platform=macosx&rversion=4.3"),
        source("tidytest", "1.2-0"),
    )
    .await
    .assert_status(201);
    let bin = client
        .get(&format!("{base}/bin/windows/contrib/4.3/PACKAGES"))
        .await
        .expect_status(200)
        .text();
    assert!(bin.starts_with("Package: tidytest\nVersion: 1.2-0\n") && !bin.contains("other"));
    let got = client
        .get(&format!("{base}/bin/windows/contrib/4.3/tidytest_1.2-0.zip"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), win.as_slice());
    client
        .get(&format!("{base}/bin/macosx/contrib/4.3/tidytest_1.2-0.tgz"))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/bin/windows/contrib/4.2/PACKAGES"))
        .await
        .assert_status(200);
    // The source file is not in the binary directory.
    client
        .get(&format!("{base}/bin/windows/contrib/4.3/tidytest_1.2-0.tar.gz"))
        .await
        .assert_status(404);

    delete(&server, "bob", &format!("{base}/src/contrib/other_0.1.tar.gz"))
        .await
        .assert_status(403);
    delete(&server, "alice", &format!("{base}/src/contrib/other_0.1.tar.gz"))
        .await
        .assert_status(204);
    let index = client.get(&format!("{base}/src/contrib/PACKAGES")).await.text();
    assert!(!index.contains("Package: other"));
}
