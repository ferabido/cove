//! Pub: the upload flow of `dart pub publish`, package documents and archives (replayed at HTTP level; the
//! `dart` client is not installed on the development machine).

use crate::formats::*;

fn archive(name: &str, version: &str) -> Vec<u8> {
    let pubspec = format!(
        "name: {name}\nversion: {version}\ndescription: A package\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\ndependencies:\n  http: ^1.0.0\n"
    );
    tar_gz(&[
        ("pubspec.yaml", pubspec.as_bytes()),
        ("lib/a.dart", b"void a() {}"),
    ])
}

#[tokio::test]
async fn pub_packages_are_published_listed_and_downloaded() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/pub";
    let new = format!("{base}/api/packages/versions/new");
    client.get(&new).await.assert_status(401);
    get_as(&server, "bob", &new).await.assert_status(403);
    let started = get_as(&server, "alice", &new).await.expect_status(200);
    let doc: serde_json::Value = started.json();
    assert!(
        doc["url"]
            .as_str()
            .unwrap()
            .ends_with("/api/packages/alice/pub/api/packages/versions/newUpload")
    );
    assert!(doc["fields"].as_object().unwrap().is_empty());

    let up = format!("{base}/api/packages/versions/newUpload");
    for (version, status) in [
        ("1.0.0", 204),
        ("1.1.0", 204),
        ("1.2.0-beta.1", 204),
        ("1.0.0", 409),
    ] {
        let (ct, body) = multipart(&[("file", Some("package.tar.gz"), &archive("my_pkg", version))]);
        let response = post_ct(&server, "alice", &up, &ct, body)
            .await
            .expect_status(status);
        if status == 204 {
            assert!(
                response
                    .header("location")
                    .unwrap()
                    .ends_with("/api/packages/versions/newUploadFinish")
            );
        }
    }
    let (ct, junk) = multipart(&[("file", Some("p.tar.gz"), b"junk".as_slice())]);
    post_ct(&server, "alice", &up, &ct, junk).await.assert_status(400);
    let finish = client
        .get(&format!("{base}/api/packages/versions/newUploadFinish"))
        .await
        .expect_status(200);
    assert_eq!(
        finish.json::<serde_json::Value>()["success"]["message"],
        "Successfully uploaded package."
    );

    let package = client
        .get(&format!("{base}/api/packages/my_pkg"))
        .await
        .expect_status(200);
    assert_eq!(
        package.header("content-type"),
        Some("application/vnd.pub.v2+json")
    );
    let doc: serde_json::Value = package.json();
    assert_eq!(doc["name"], "my_pkg");
    assert_eq!(doc["latest"]["version"], "1.1.0");
    assert_eq!(doc["versions"].as_array().unwrap().len(), 3);
    assert_eq!(doc["latest"]["pubspec"]["environment"]["sdk"], ">=3.0.0 <4.0.0");
    let url = doc["latest"]["archive_url"].as_str().unwrap();
    assert!(url.ends_with("/api/packages/alice/pub/api/archives/my_pkg-1.1.0.tar.gz"));
    let sha = doc["latest"]["archive_sha256"].as_str().unwrap().to_owned();
    assert_eq!(sha, sha256_hex(&archive("my_pkg", "1.1.0")));
    let one = client
        .get(&format!("{base}/api/packages/my_pkg/1.2.0-beta.1"))
        .await
        .expect_status(200);
    assert_eq!(one.json::<serde_json::Value>()["version"], "1.2.0-beta.1");
    client
        .get(&format!("{base}/api/packages/nothing"))
        .await
        .assert_status(404);

    let got = client
        .get(&format!("{base}/api/archives/my_pkg-1.2.0-beta.1.tar.gz"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), archive("my_pkg", "1.2.0-beta.1").as_slice());
    client
        .get(&format!("{base}/api/archives/my_pkg-9.tar.gz"))
        .await
        .assert_status(404);
}
