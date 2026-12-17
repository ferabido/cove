//! npm: publish, packument, tarballs, dist-tags, search, unpublish.

use cove_test::TestServer;
use serde_json::{Value, json};

use crate::formats::*;

fn publish_doc(name: &str, version: &str, tarball: &[u8], tag: Option<&str>) -> Value {
    let base = name.rsplit('/').next().unwrap();
    let file = format!("{name}-{version}.tgz");
    json!({
        "_id": name, "name": name, "description": "a test package",
        "dist-tags": {tag.unwrap_or("latest"): version},
        "versions": {version: {
            "name": name, "version": version, "description": "a test package",
            "dependencies": {"left-pad": "^1.0.0"},
            "_id": format!("{name}@{version}"),
            "dist": {"tarball": format!("http://x/{base}.tgz"), "shasum": "00"},
        }},
        "access": null,
        "_attachments": {file: {"content_type": "application/octet-stream", "data": base64(tarball), "length": tarball.len()}},
    })
}

fn base64(bytes: &[u8]) -> String {
    use base64ct::{Base64, Encoding};
    Base64::encode_string(bytes)
}

async fn publish(server: &TestServer, user: &str, path: &str, doc: &Value) -> cove_test::TestResponse {
    put_ct(
        server,
        user,
        path,
        "application/json",
        doc.to_string().into_bytes(),
    )
    .await
}

#[tokio::test]
async fn npm_packages_are_published_installed_tagged_and_removed() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let tarball = tar_gz(&[("package/package.json", b"{}"), ("package/index.js", b"1")]);
    let base = "/api/packages/alice/npm";

    // Publishing needs credentials and the right owner.
    let doc = publish_doc("demo", "1.0.0", &tarball, None);
    let anonymous = client
        .send(
            client
                .reqwest()
                .put(client.url(&format!("{base}/demo")))
                .body(doc.to_string()),
        )
        .await;
    anonymous.assert_status(401);
    publish(&server, "bob", &format!("{base}/demo"), &doc)
        .await
        .assert_status(403);
    // The name in the URL must be the name in the document.
    publish(&server, "alice", &format!("{base}/other"), &doc)
        .await
        .assert_status(400);
    publish(&server, "alice", &format!("{base}/demo"), &doc)
        .await
        .assert_status(201);
    // A version is published once.
    publish(&server, "alice", &format!("{base}/demo"), &doc)
        .await
        .assert_status(409);

    // The packument: dist, tags, times.
    let packument: Value = client
        .get(&format!("{base}/demo"))
        .await
        .assert_status(200)
        .json();
    assert_eq!(packument["name"], "demo");
    assert_eq!(packument["dist-tags"]["latest"], "1.0.0");
    let version = &packument["versions"]["1.0.0"];
    assert_eq!(version["dependencies"]["left-pad"], "^1.0.0");
    let tarball_url = version["dist"]["tarball"].as_str().unwrap();
    assert!(
        tarball_url.ends_with("/api/packages/alice/npm/demo/-/1.0.0/demo-1.0.0.tgz"),
        "{tarball_url}"
    );
    assert!(
        version["dist"]["integrity"]
            .as_str()
            .unwrap()
            .starts_with("sha512-")
    );
    assert_eq!(version["dist"]["shasum"].as_str().unwrap().len(), 40);
    assert!(packument["time"]["1.0.0"].is_string());

    // The tarball, by the URL of the packument and by file name alone.
    let got = client.get(&format!("{base}/demo/-/1.0.0/demo-1.0.0.tgz")).await;
    got.assert_status(200);
    assert_eq!(got.body(), tarball.as_slice());
    assert_eq!(
        client.get(&format!("{base}/demo/-/demo-1.0.0.tgz")).await.body(),
        tarball.as_slice()
    );

    // A second version with another tag; `latest` stays unless it is set.
    let second = publish_doc("demo", "2.0.0-beta.1", &tarball, Some("next"));
    publish(&server, "alice", &format!("{base}/demo"), &second)
        .await
        .assert_status(201);
    let tags: Value = client
        .get(&format!("{base}/-/package/demo/dist-tags"))
        .await
        .json();
    assert_eq!(tags["next"], "2.0.0-beta.1");
    assert_eq!(tags["latest"], "1.0.0");
    let put_tag = |tag: &str, version: &str| {
        let url = client.url(&format!("{base}/-/package/demo/dist-tags/{tag}"));
        as_user(client.reqwest().put(url), "alice").body(json!(version).to_string())
    };
    client.send(put_tag("stable", "1.0.0")).await.assert_status(200);
    client.send(put_tag("stable", "9.9.9")).await.assert_status(404);
    let tags: Value = client
        .get(&format!("{base}/-/package/demo/dist-tags"))
        .await
        .json();
    assert_eq!(tags["stable"], "1.0.0");
    delete(
        &server,
        "alice",
        &format!("{base}/-/package/demo/dist-tags/stable"),
    )
    .await
    .assert_status(200);
    let tags: Value = client
        .get(&format!("{base}/-/package/demo/dist-tags"))
        .await
        .json();
    assert!(tags.get("stable").is_none());

    // Search.
    let found: Value = client.get(&format!("{base}/-/v1/search?text=dem")).await.json();
    assert_eq!(found["total"], 1);
    assert_eq!(found["objects"][0]["package"]["name"], "demo");
    client.get(&format!("{base}/-/ping")).await.assert_status(200);

    // Unpublish one version, then the package.
    delete(
        &server,
        "alice",
        &format!("{base}/demo/-/2.0.0-beta.1/demo-2.0.0-beta.1.tgz/-rev/1"),
    )
    .await
    .assert_status(200);
    let packument: Value = client.get(&format!("{base}/demo")).await.json();
    assert!(packument["versions"].get("2.0.0-beta.1").is_none());
    delete(&server, "bob", &format!("{base}/demo/-rev/1"))
        .await
        .assert_status(403);
    delete(&server, "alice", &format!("{base}/demo/-rev/1"))
        .await
        .assert_status(200);
    client.get(&format!("{base}/demo")).await.assert_status(404);
}

#[tokio::test]
async fn scoped_npm_packages_use_an_encoded_slash() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let tarball = tar_gz(&[("package/package.json", b"{}")]);
    let base = "/api/packages/alice/npm";
    let doc = publish_doc("@acme/tool", "0.1.0", &tarball, None);
    publish(&server, "alice", &format!("{base}/@acme%2ftool"), &doc)
        .await
        .assert_status(201);
    for path in [format!("{base}/@acme%2ftool"), format!("{base}/@acme/tool")] {
        let packument: Value = client.get(&path).await.assert_status(200).json();
        assert_eq!(packument["name"], "@acme/tool");
        let url = packument["versions"]["0.1.0"]["dist"]["tarball"]
            .as_str()
            .unwrap();
        assert!(url.ends_with("/npm/@acme/tool/-/0.1.0/tool-0.1.0.tgz"), "{url}");
    }
    let got = client
        .get(&format!("{base}/@acme/tool/-/0.1.0/tool-0.1.0.tgz"))
        .await;
    got.assert_status(200);
    assert_eq!(got.body(), tarball.as_slice());
    // The token form of `npm` (`_authToken`): Bearer; a read-only token does not publish.
    let write = make_token(&server, "alice", "write:package").await;
    let read = make_token(&server, "alice", "read:package").await;
    let second = publish_doc("tokened", "1.0.0", &tarball, None);
    let url = client.url(&format!("{base}/tokened"));
    client
        .send(
            client
                .reqwest()
                .put(&url)
                .bearer_auth(&read)
                .body(second.to_string()),
        )
        .await
        .assert_status(403);
    client
        .send(
            client
                .reqwest()
                .put(&url)
                .bearer_auth(&write)
                .body(second.to_string()),
        )
        .await
        .assert_status(201);
}
