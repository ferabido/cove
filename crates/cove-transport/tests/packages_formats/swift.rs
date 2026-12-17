//! Swift: the package registry of SE-0292 (replayed at HTTP level; the `swift` client is not installed on
//! the development machine).

use crate::formats::*;

fn source(version_tag: &str) -> Vec<u8> {
    zip(&[
        (
            "LinkedList/Package.swift",
            format!("// swift-tools-version:5.5\n// {version_tag}\nimport PackageDescription\n").as_bytes(),
        ),
        (
            "LinkedList/Package@swift-5.9.swift",
            b"// swift-tools-version: 5.9\nimport PackageDescription\n",
        ),
        (
            "LinkedList/Sources/LinkedList/List.swift",
            b"public struct List {}",
        ),
    ])
}

async fn publish(
    server: &cove_test::TestServer,
    user: &str,
    path: &str,
    archive: Vec<u8>,
    with_meta: bool,
) -> cove_test::TestResponse {
    let meta = br#"{"author":{"name":"Mona"},"description":"A list","repositoryURLs":["https://github.com/mona/LinkedList.git"]}"#;
    let mut parts: Vec<(&str, Option<&str>, &[u8])> =
        vec![("source-archive", Some("LinkedList.zip"), &archive)];
    if with_meta {
        parts.push(("metadata", None, meta));
    }
    let (ct, body) = multipart(&parts);
    let client = server.client();
    client
        .send(
            as_user(client.reqwest().put(client.url(path)), user)
                .header("content-type", ct)
                .header("accept", "application/vnd.swift.registry.v1+json")
                .header("content-version", "1")
                .body(body),
        )
        .await
}

#[tokio::test]
async fn swift_releases_are_published_and_resolved() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/swift";
    post_ct(
        &server,
        "alice",
        &format!("{base}/login"),
        "application/json",
        vec![],
    )
    .await
    .assert_status(200);
    client
        .send(client.reqwest().post(client.url(&format!("{base}/login"))))
        .await
        .assert_status(401);

    publish(
        &server,
        "bob",
        &format!("{base}/mona/LinkedList/1.0.0"),
        source("a"),
        true,
    )
    .await
    .assert_status(403);
    let created = publish(
        &server,
        "alice",
        &format!("{base}/mona/LinkedList/1.0.0"),
        source("a"),
        true,
    )
    .await
    .expect_status(201);
    assert!(
        created
            .header("location")
            .unwrap()
            .ends_with("/api/packages/alice/swift/mona/LinkedList/1.0.0")
    );
    assert_eq!(created.header("content-version"), Some("1"));
    publish(
        &server,
        "alice",
        &format!("{base}/mona/LinkedList/1.0.0"),
        source("a"),
        true,
    )
    .await
    .assert_status(409);
    publish(
        &server,
        "alice",
        &format!("{base}/mona/LinkedList/1.1.0"),
        source("b"),
        false,
    )
    .await
    .assert_status(201);
    publish(
        &server,
        "alice",
        &format!("{base}/mona/Bad_/1.1.0-"),
        source("b"),
        false,
    )
    .await
    .assert_status(400);
    // The bare archive is accepted too.
    put_ct(
        &server,
        "alice",
        &format!("{base}/mona/Plain/1.0.0"),
        "application/zip",
        source("c"),
    )
    .await
    .assert_status(201);
    let (ct, junk) = multipart(&[("source-archive", Some("x.zip"), b"junk".as_slice())]);
    put_ct(&server, "alice", &format!("{base}/mona/Junk/1.0.0"), &ct, junk)
        .await
        .assert_status(400);

    let list = client
        .get(&format!("{base}/mona/LinkedList"))
        .await
        .expect_status(200);
    assert_eq!(list.header("content-version"), Some("1"));
    let doc: serde_json::Value = list.json();
    assert!(
        doc["releases"]["1.0.0"]["url"]
            .as_str()
            .unwrap()
            .ends_with("/swift/mona/LinkedList/1.0.0")
    );
    assert!(doc["releases"]["1.1.0"].is_object());
    client
        .get(&format!("{base}/mona/Nothing"))
        .await
        .assert_status(404);

    let release: serde_json::Value = client
        .get(&format!("{base}/mona/LinkedList/1.0.0"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(release["id"], "mona.LinkedList");
    assert_eq!(release["resources"][0]["name"], "source-archive");
    assert_eq!(release["resources"][0]["checksum"], sha256_hex(&source("a")));
    assert_eq!(release["metadata"]["author"]["name"], "Mona");

    let archive = client
        .get(&format!("{base}/mona/LinkedList/1.0.0.zip"))
        .await
        .expect_status(200);
    assert_eq!(archive.body(), source("a").as_slice());
    assert!(archive.header("digest").unwrap().starts_with("sha-256="));

    let manifest = client
        .get(&format!("{base}/mona/LinkedList/1.0.0/Package.swift"))
        .await
        .expect_status(200);
    assert_eq!(manifest.header("content-type"), Some("text/x-swift"));
    assert!(manifest.text().contains("swift-tools-version:5.5"));
    let link = manifest
        .headers()
        .get_all("link")
        .iter()
        .next()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        link.contains("rel=\"alternate\"")
            && link.contains("filename=\"Package@swift-5.9.swift\"")
            && link.contains("swift-tools-version=\"5.9\""),
        "{link}"
    );
    let alternate = client
        .get(&format!(
            "{base}/mona/LinkedList/1.0.0/Package.swift?swift-version=5.9"
        ))
        .await
        .expect_status(200);
    assert!(alternate.text().contains("swift-tools-version: 5.9"));

    let ids: serde_json::Value = client
        .get(&format!(
            "{base}/identifiers?url=https://github.com/mona/LinkedList"
        ))
        .await
        .expect_status(200)
        .json();
    assert_eq!(ids["identifiers"][0], "mona.LinkedList");
    client
        .get(&format!("{base}/identifiers?url=https://example.com/none"))
        .await
        .assert_status(404);
    let problem = client
        .get(&format!("{base}/mona/LinkedList/9.9.9"))
        .await
        .expect_status(404);
    assert_eq!(problem.header("content-type"), Some("application/problem+json"));
    delete(&server, "alice", &format!("{base}/mona/LinkedList/1.1.0"))
        .await
        .assert_status(204);
    client
        .get(&format!("{base}/mona/LinkedList/1.1.0"))
        .await
        .assert_status(404);
}
