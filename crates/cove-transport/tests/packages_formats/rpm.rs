//! RPM: uploads, repodata, downloads, groups.

use serde_json::Value;

use crate::formats::*;

fn gunzip(bytes: &[u8]) -> String {
    let mut text = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(bytes), &mut text).unwrap();
    text
}

#[tokio::test]
async fn rpm_packages_are_uploaded_and_described_by_repodata() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/rpm";
    let hello = rpm("hello", "2.0", "1", "x86_64");

    put(&server, "bob", &format!("{base}/upload"), hello.clone())
        .await
        .assert_status(403);
    put(&server, "alice", &format!("{base}/upload"), hello.clone())
        .await
        .assert_status(201);
    put(&server, "alice", &format!("{base}/upload"), hello.clone())
        .await
        .assert_status(409);
    put(&server, "alice", &format!("{base}/upload"), "junk")
        .await
        .assert_status(400);
    put(
        &server,
        "alice",
        &format!("{base}/stable/upload"),
        rpm("hello", "2.0", "1", "x86_64"),
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/repodata/upload"),
        hello.clone(),
    )
    .await
    .assert_status(404);

    // repomd.xml names the three files by the SHA-256 of their compressed bytes.
    let repomd = client
        .get(&format!("{base}/repodata/repomd.xml"))
        .await
        .expect_status(200)
        .text();
    assert!(
        repomd.contains("<data type=\"primary\">")
            && repomd.contains("<data type=\"filelists\">")
            && repomd.contains("<data type=\"other\">")
    );
    let href = repomd
        .split("<location href=\"")
        .map(|s| s.split('"').next().unwrap())
        .find(|h| h.ends_with("-primary.xml.gz"))
        .unwrap()
        .to_owned();
    let primary_gz = client.get(&format!("{base}/{href}")).await.expect_status(200);
    assert_eq!(
        href,
        format!("repodata/{}-primary.xml.gz", sha256_hex(primary_gz.body()))
    );
    let primary = gunzip(primary_gz.body());
    assert!(primary.contains("packages=\"1\""), "{primary}");
    assert!(primary.contains("<name>hello</name>") && primary.contains("<arch>x86_64</arch>"));
    assert!(primary.contains("<version epoch=\"0\" ver=\"2.0\" rel=\"1\"/>"));
    assert!(primary.contains(&format!(
        "<checksum type=\"sha256\" pkgid=\"YES\">{}</checksum>",
        sha256_hex(&hello)
    )));
    assert!(primary.contains("<location href=\"package/hello/2.0-1/x86_64\"/>"));
    assert!(primary.contains(&format!("<size package=\"{}\" installed=\"4096\"", hello.len())));
    assert!(primary.contains("<rpm:license>MIT</rpm:license>"));
    assert!(primary.contains("<rpm:entry name=\"hello\" flags=\"EQ\" epoch=\"0\" ver=\"2.0\" rel=\"1\"/>"));
    assert!(primary.contains("<rpm:entry name=\"/bin/sh\"/>"));
    assert!(!primary.contains("rpmlib("), "rpmlib requirements are left out");
    assert!(primary.contains("<file>/usr/bin/hello</file>"));
    assert!(!primary.contains("README"));
    let filelists_href = repomd
        .split("<location href=\"")
        .map(|s| s.split('"').next().unwrap())
        .find(|h| h.ends_with("-filelists.xml.gz"))
        .unwrap()
        .to_owned();
    let filelists = gunzip(client.get(&format!("{base}/{filelists_href}")).await.body());
    assert!(
        filelists.contains("<file>/usr/share/doc/README</file>")
            && filelists.contains("<file>/usr/bin/hello</file>"),
        "{filelists}"
    );
    client
        .get(&format!("{base}/repodata/0000-primary.xml.gz"))
        .await
        .assert_status(404);

    // The package, the groups, the client's .repo file.
    let got = client
        .get(&format!("{base}/package/hello/2.0-1/x86_64"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), hello.as_slice());
    client
        .get(&format!("{base}/stable/package/hello/2.0-1/x86_64"))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/stable/repodata/repomd.xml"))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/other/repodata/repomd.xml"))
        .await
        .assert_status(404);
    let repo = client
        .get(&format!("{base}.repo"))
        .await
        .expect_status(200)
        .text();
    assert!(
        repo.contains("[alice]\n")
            && repo.contains("baseurl=http://")
            && repo.contains("/api/packages/alice/rpm\n")
            && repo.contains("gpgcheck=0")
    );
    client.get(&format!("{base}/rpm.repo")).await.assert_status(200);
    let repo = client
        .get(&format!("{base}/stable.repo"))
        .await
        .expect_status(200)
        .text();
    assert!(repo.contains("[alice-stable]\n") && repo.contains("/api/packages/alice/rpm/stable\n"));

    delete(&server, "alice", &format!("{base}/package/hello/2.0-1/x86_64"))
        .await
        .assert_status(204);
    client
        .get(&format!("{base}/package/hello/2.0-1/x86_64"))
        .await
        .assert_status(404);
    client
        .get(&format!("{base}/stable/package/hello/2.0-1/x86_64"))
        .await
        .assert_status(200);
    let _: Option<Value> = None;
}
