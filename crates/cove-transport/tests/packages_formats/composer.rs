//! Composer: packages.json, uploads, metadata, downloads.

use serde_json::Value;

use crate::formats::*;

fn package_zip(name: &str) -> Vec<u8> {
    let composer = format!(
        r#"{{"name":"{name}","description":"A tool","type":"library","require":{{"php":">=8.1"}},"autoload":{{"psr-4":{{"Acme\\":"src/"}}}}}}"#
    );
    zip(&[
        ("tool-main/composer.json", composer.as_bytes()),
        ("tool-main/src/Tool.php", b"<?php"),
    ])
}

#[tokio::test]
async fn composer_packages_are_uploaded_and_resolved() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/composer";
    let archive = package_zip("acme/tool");

    let root: Value = client
        .get(&format!("{base}/packages.json"))
        .await
        .assert_status(200)
        .json();
    assert!(
        root["metadata-url"]
            .as_str()
            .unwrap()
            .ends_with("/api/packages/alice/composer/p2/%package%.json")
    );
    assert!(root["list"].is_string());

    put(&server, "bob", &format!("{base}?version=1.0.0"), archive.clone())
        .await
        .assert_status(403);
    put(
        &server,
        "alice",
        &format!("{base}?version=1.0.0"),
        archive.clone(),
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}?version=1.0.0"),
        archive.clone(),
    )
    .await
    .assert_status(409);
    put(&server, "alice", base, archive.clone())
        .await
        .assert_status(400);
    put(
        &server,
        "alice",
        &format!("{base}?version=1.1.0"),
        archive.clone(),
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}?version=1.2.0"),
        package_zip("Bad_Name"),
    )
    .await
    .assert_status(400);

    let meta: Value = client
        .get(&format!("{base}/p2/acme/tool.json"))
        .await
        .assert_status(200)
        .json();
    let versions = meta["packages"]["acme/tool"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["version"], "1.1.0");
    assert_eq!(versions[0]["version_normalized"], "1.1.0.0");
    assert_eq!(versions[0]["require"]["php"], ">=8.1");
    let dist = &versions[0]["dist"];
    assert_eq!(dist["type"], "zip");
    // Composer's `shasum` is the SHA-1 of the archive.
    assert_eq!(dist["shasum"].as_str().unwrap().len(), 40);
    let path = dist["url"]
        .as_str()
        .unwrap()
        .split_once("/api/")
        .map(|(_, p)| format!("/api/{p}"))
        .unwrap();
    let got = client.get(&path).await.expect_status(200);
    assert_eq!(got.body(), archive.as_slice());
    // Composer asks for the dev file too; it does not exist.
    client
        .get(&format!("{base}/p2/acme/tool~dev.json"))
        .await
        .assert_status(404);
    client
        .get(&format!("{base}/p2/acme/none.json"))
        .await
        .assert_status(404);

    let list: Value = client.get(&format!("{base}/list.json")).await.json();
    assert_eq!(list["packageNames"][0], "acme/tool");
    let found: Value = client.get(&format!("{base}/search.json?q=tool")).await.json();
    assert_eq!(found["total"], 1);

    delete(&server, "alice", &format!("{base}/acme/tool/1.0.0"))
        .await
        .assert_status(204);
    let meta: Value = client.get(&format!("{base}/p2/acme/tool.json")).await.json();
    assert_eq!(meta["packages"]["acme/tool"].as_array().unwrap().len(), 1);
    delete(&server, "alice", &format!("{base}/acme/tool"))
        .await
        .assert_status(204);
    client
        .get(&format!("{base}/p2/acme/tool.json"))
        .await
        .assert_status(404);
}
