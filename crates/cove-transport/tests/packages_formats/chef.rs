//! Chef: the Supermarket API (`knife` and Berkshelf talk to it), replayed by hand. `knife` is not installed in
//! the test environment, and its signed-header login is not implemented (`docs/dev/packages.md`).

use serde_json::{Value, json};

use crate::formats::*;

fn cookbook(name: &str, version: &str) -> Vec<u8> {
    let metadata = json!({
        "name": name, "version": version, "description": "Installs things", "maintainer": "Alice",
        "license": "MIT", "platforms": {"ubuntu": ">= 0.0.0"}, "dependencies": {"apt": ">= 2.0"},
    })
    .to_string();
    tar_gz(&[
        (&format!("{name}/metadata.json"), metadata.as_bytes()),
        (&format!("{name}/recipes/default.rb"), b"package 'x'\n"),
    ])
}

fn publish_body(tarball: &[u8]) -> (String, Vec<u8>) {
    multipart(&[
        ("cookbook", None, br#"{"category":"Other"}"#.as_slice()),
        ("tarball", Some("cookbook.tgz"), tarball),
    ])
}

#[tokio::test]
async fn chef_supermarket_publishes_lists_and_serves_cookbooks() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/chef/api/v1";
    let v1 = cookbook("webapp", "1.0.0");
    let (ct, body) = publish_body(&v1);

    post_ct(&server, "bob", &format!("{base}/cookbooks"), &ct, body.clone())
        .await
        .assert_status(403);
    let created = post_ct(&server, "alice", &format!("{base}/cookbooks"), &ct, body.clone())
        .await
        .expect_status(201);
    let created: Value = created.json();
    assert!(
        created["uri"]
            .as_str()
            .unwrap()
            .ends_with("/api/v1/cookbooks/webapp")
    );
    post_ct(&server, "alice", &format!("{base}/cookbooks"), &ct, body)
        .await
        .assert_status(409);
    let (ct2, body2) = publish_body(&cookbook("webapp", "1.1"));
    post_ct(&server, "alice", &format!("{base}/cookbooks"), &ct2, body2)
        .await
        .assert_status(201);
    let (ct3, junk) = publish_body(b"junk");
    post_ct(&server, "alice", &format!("{base}/cookbooks"), &ct3, junk)
        .await
        .assert_status(400);
    let (ct4, bad) = publish_body(&cookbook("badver", "1"));
    post_ct(&server, "alice", &format!("{base}/cookbooks"), &ct4, bad)
        .await
        .assert_status(400);
    // A tarball with a metadata.rb only is read as well.
    let rb = tar_gz(&[(
        "rubbook/metadata.rb",
        b"name 'rubbook'\nversion '0.3.1'\ndepends 'apt', '~> 2.0'\n",
    )]);
    let (ct5, rb_body) = publish_body(&rb);
    post_ct(&server, "alice", &format!("{base}/cookbooks"), &ct5, rb_body)
        .await
        .assert_status(201);

    // The universe is what Berkshelf resolves with.
    let universe: Value = client
        .get(&format!("{base}/universe"))
        .await
        .expect_status(200)
        .json();
    let entry = &universe["webapp"]["1.0.0"];
    assert_eq!(entry["location_type"], "opscode");
    assert!(
        entry["download_url"]
            .as_str()
            .unwrap()
            .ends_with("/cookbooks/webapp/versions/1.0.0/download")
    );
    assert_eq!(entry["dependencies"]["apt"], ">= 2.0");
    assert_eq!(universe["rubbook"]["0.3.1"]["dependencies"]["apt"], "~> 2.0");
    client
        .get("/api/packages/alice/chef/universe")
        .await
        .assert_status(200);

    let info: Value = client
        .get(&format!("{base}/cookbooks/webapp"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(info["name"], "webapp");
    assert_eq!(info["maintainer"], "Alice");
    assert_eq!(info["category"], "Other");
    assert!(
        info["latest_version"]
            .as_str()
            .unwrap()
            .ends_with("/cookbooks/webapp/versions/1.1")
    );
    assert_eq!(info["versions"].as_array().unwrap().len(), 2);
    client
        .get(&format!("{base}/cookbooks/missing"))
        .await
        .assert_status(404);

    let version: Value = client
        .get(&format!("{base}/cookbooks/webapp/versions/1.0.0"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(version["version"], "1.0.0");
    assert_eq!(version["license"], "MIT");
    assert_eq!(version["tarball_file_size"], v1.len());
    assert_eq!(version["supports"]["ubuntu"], ">= 0.0.0");
    let latest: Value = client
        .get(&format!("{base}/cookbooks/webapp/versions/latest"))
        .await
        .json();
    assert_eq!(latest["version"], "1.1");

    let got = client
        .get(&format!("{base}/cookbooks/webapp/versions/1.0.0/download"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), v1.as_slice());
    client
        .get(&format!("{base}/cookbooks/webapp/versions/latest/download"))
        .await
        .assert_status(200);

    let search: Value = client
        .get(&format!("{base}/search?q=web&start=0&items=10"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(search["total"], 1);
    assert_eq!(search["items"][0]["cookbook_name"], "webapp");
    assert_eq!(search["items"][0]["cookbook_maintainer"], "Alice");
    let all: Value = client.get(&format!("{base}/cookbooks?items=1")).await.json();
    assert_eq!(all["total"], 2);
    assert_eq!(all["items"].as_array().unwrap().len(), 1);

    delete(&server, "bob", &format!("{base}/cookbooks/webapp/versions/1.0.0"))
        .await
        .assert_status(403);
    delete(
        &server,
        "alice",
        &format!("{base}/cookbooks/webapp/versions/1.0.0"),
    )
    .await
    .assert_status(200);
    client
        .get(&format!("{base}/cookbooks/webapp/versions/1.0.0"))
        .await
        .assert_status(404);
    delete(&server, "alice", &format!("{base}/cookbooks/webapp"))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/cookbooks/webapp"))
        .await
        .assert_status(404);
}
