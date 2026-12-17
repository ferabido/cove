//! Vagrant: box upload, the metadata document `vagrant box add` reads, downloads (replayed at HTTP level;
//! the `vagrant` client is not installed on the development machine).

use crate::formats::*;

fn boxfile(description: &str) -> Vec<u8> {
    let info = format!("{{\"description\":\"{description}\",\"homepage\":\"https://example.com\"}}");
    tar_gz(&[
        ("metadata.json", br#"{"provider":"virtualbox"}"#),
        ("info.json", info.as_bytes()),
        ("Vagrantfile", b"Vagrant.configure(2) {}"),
    ])
}

#[tokio::test]
async fn vagrant_boxes_are_uploaded_described_and_downloaded() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/vagrant";
    let vbox = boxfile("A base box");

    put(
        &server,
        "bob",
        &format!("{base}/ubuntu/1.0.0/virtualbox"),
        vbox.clone(),
    )
    .await
    .assert_status(403);
    put(
        &server,
        "alice",
        &format!("{base}/ubuntu/1.0.0/virtualbox"),
        vbox.clone(),
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/ubuntu/1.0.0/virtualbox"),
        vbox.clone(),
    )
    .await
    .assert_status(409);
    put(
        &server,
        "alice",
        &format!("{base}/ubuntu/1.0.0/libvirt"),
        b"opaque".to_vec(),
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/ubuntu/1.1.0/virtualbox"),
        vbox.clone(),
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/ubuntu/x/virtualbox"),
        vbox.clone(),
    )
    .await
    .assert_status(400);
    put(
        &server,
        "alice",
        &format!("{base}/ubuntu/2.0.0/virtualbox"),
        Vec::new(),
    )
    .await
    .assert_status(400);

    let head = client
        .send(client.reqwest().head(client.url(&format!("{base}/ubuntu"))))
        .await
        .expect_status(200);
    assert_eq!(head.header("content-type"), Some("application/json"));
    let doc: serde_json::Value = client
        .get(&format!("{base}/ubuntu"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(doc["name"], "ubuntu");
    assert_eq!(doc["description"], "A base box");
    assert_eq!(doc["versions"][0]["version"], "1.1.0");
    let first = &doc["versions"][1]["providers"];
    assert_eq!(first.as_array().unwrap().len(), 2);
    let virtualbox = first
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "virtualbox")
        .unwrap();
    assert_eq!(virtualbox["checksum_type"], "sha512");
    use sha2::Digest;
    let sum: String = sha2::Sha512::digest(&vbox)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(virtualbox["checksum"], sum);
    let url = virtualbox["url"].as_str().unwrap();
    assert!(url.ends_with("/api/packages/alice/vagrant/ubuntu/1.0.0/virtualbox.box"));

    let got = client
        .get(&format!("{base}/ubuntu/1.0.0/virtualbox.box"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), vbox.as_slice());
    client.get(&format!("{base}/nothing")).await.assert_status(404);
    delete(&server, "alice", &format!("{base}/ubuntu/1.0.0/libvirt"))
        .await
        .assert_status(204);
    client
        .get(&format!("{base}/ubuntu/1.0.0/libvirt.box"))
        .await
        .assert_status(404);
}
