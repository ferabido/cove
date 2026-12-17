//! Maven: deploy, resolve, checksums, generated metadata, snapshots.

use sha1::Digest as _;

use crate::formats::*;

const POM: &str = r#"<?xml version="1.0"?><project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId><artifactId>app</artifactId><version>1.0</version><name>The App</name><description>An app</description></project>"#;

#[tokio::test]
async fn maven_artifacts_are_deployed_and_resolved() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/maven/org/example/app";
    let jar = b"PK-not-really-a-jar".to_vec();

    // mvn deploy: jar, pom, their checksums, then the artifact metadata.
    put(&server, "bob", &format!("{base}/1.0/app-1.0.jar"), jar.clone())
        .await
        .assert_status(403);
    put(&server, "alice", &format!("{base}/1.0/app-1.0.jar"), jar.clone())
        .await
        .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/1.0/app-1.0.jar.sha1"),
        "ignored",
    )
    .await
    .assert_status(201);
    put(&server, "alice", &format!("{base}/1.0/app-1.0.pom"), POM)
        .await
        .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/maven-metadata.xml"),
        "<metadata/>",
    )
    .await
    .assert_status(201);
    put(&server, "alice", &format!("{base}/1.0/app-1.0.jar"), "again")
        .await
        .assert_status(409);
    put(&server, "alice", "/api/packages/alice/maven/a/b", "x")
        .await
        .assert_status(400);

    // Resolve: files, checksums computed from the stored bytes, generated metadata.
    let got = client
        .get(&format!("{base}/1.0/app-1.0.jar"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), jar.as_slice());
    let sha1 = client
        .get(&format!("{base}/1.0/app-1.0.jar.sha1"))
        .await
        .assert_status(200)
        .text();
    let expected: String = sha1::Sha1::digest(&jar)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(sha1, expected);
    assert_eq!(
        client
            .get(&format!("{base}/1.0/app-1.0.jar.md5"))
            .await
            .text()
            .len(),
        32
    );
    assert_eq!(
        client.get(&format!("{base}/1.0/app-1.0.jar.sha256")).await.text(),
        sha256_hex(&jar)
    );
    client
        .get(&format!("{base}/1.0/app-1.0.jar.sha512"))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/1.0/app-9.jar"))
        .await
        .assert_status(404);

    put(&server, "alice", &format!("{base}/1.1/app-1.1.jar"), "v11")
        .await
        .assert_status(201);
    let metadata = client
        .get(&format!("{base}/maven-metadata.xml"))
        .await
        .assert_status(200)
        .text();
    assert!(metadata.contains("<groupId>org.example</groupId>"));
    assert!(metadata.contains("<artifactId>app</artifactId>"));
    assert!(metadata.contains("<latest>1.1</latest>"));
    assert!(metadata.contains("<release>1.1</release>"));
    assert!(metadata.contains("<version>1.0</version>"));
    let md5 = client
        .get(&format!("{base}/maven-metadata.xml.md5"))
        .await
        .assert_status(200)
        .text();
    assert_eq!(md5.len(), 32);
    client
        .get("/api/packages/alice/maven/org/example/nothing/maven-metadata.xml")
        .await
        .assert_status(404);

    // The pom's fields are the version's metadata.
    let version = cove_core::packages::get_version(
        server.services(),
        &cove_core::Actor::System,
        cove_core::packages::VersionRef::new(
            "alice",
            cove_core::packages::PackageType::Maven,
            "org.example:app",
            "1.0",
        ),
    )
    .await
    .unwrap();
    assert_eq!(version.metadata["name"], "The App");

    // Delete a file by path; the version stays with its other files.
    delete(&server, "alice", &format!("{base}/1.0/app-1.0.jar"))
        .await
        .assert_status(204);
    client
        .get(&format!("{base}/1.0/app-1.0.jar"))
        .await
        .assert_status(404);
    client
        .get(&format!("{base}/1.0/app-1.0.pom"))
        .await
        .assert_status(200);
}

#[tokio::test]
async fn maven_snapshots_get_version_metadata() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/maven/org/example/app/1.0-SNAPSHOT";
    for name in [
        "app-1.0-20200101.101010-1.jar",
        "app-1.0-20200102.101010-2.jar",
        "app-1.0-20200102.101010-2.pom",
    ] {
        put(&server, "alice", &format!("{base}/{name}"), name.to_owned())
            .await
            .assert_status(201);
    }
    let xml = client
        .get(&format!("{base}/maven-metadata.xml"))
        .await
        .assert_status(200)
        .text();
    assert!(xml.contains("<timestamp>20200102.101010</timestamp>"), "{xml}");
    assert!(xml.contains("<buildNumber>2</buildNumber>"));
    assert!(xml.contains("<value>1.0-20200102.101010-2</value>"));
    assert!(xml.contains("<extension>pom</extension>"));
}
