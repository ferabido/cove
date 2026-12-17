//! Cargo: sparse index, publish, yank, download, search.

use serde_json::{Value, json};

use crate::formats::*;

/// The body `cargo publish` sends: JSON and crate, each with a little-endian length.
fn publish_body(meta: &Value, krate: &[u8]) -> Vec<u8> {
    let meta = meta.to_string().into_bytes();
    let mut body = Vec::new();
    body.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    body.extend_from_slice(&meta);
    body.extend_from_slice(&(krate.len() as u32).to_le_bytes());
    body.extend_from_slice(krate);
    body
}

#[tokio::test]
async fn cargo_crates_are_published_indexed_yanked_and_downloaded() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/cargo";
    let krate = tar_gz(&[("demo_crate-0.1.0/Cargo.toml", b"[package]")]);
    let meta = json!({
        "name": "demo_crate", "vers": "0.1.0", "description": "demo",
        "deps": [
            {"name": "serde", "version_req": "^1", "features": ["derive"], "optional": false,
             "default_features": true, "target": null, "kind": "normal", "registry": null},
            {"name": "real_name", "version_req": "*", "features": [], "optional": true,
             "default_features": false, "target": null, "kind": "dev", "registry": null,
             "explicit_name_in_toml": "alias"},
        ],
        "features": {"extra": ["dep:serde"]}, "authors": [], "license": "MIT", "links": null,
    });

    // config.json names the download and API roots.
    let config: Value = client
        .get(&format!("{base}/config.json"))
        .await
        .assert_status(200)
        .json();
    assert!(
        config["dl"]
            .as_str()
            .unwrap()
            .ends_with("/api/packages/alice/cargo/api/v1/crates")
    );
    assert!(
        config["api"]
            .as_str()
            .unwrap()
            .ends_with("/api/packages/alice/cargo")
    );

    // Cargo sends the token as it is in `Authorization`.
    let token = make_token(&server, "alice", "write:package").await;
    let publish = |body: Vec<u8>, token: &str| {
        client
            .reqwest()
            .put(client.url(&format!("{base}/api/v1/crates/new")))
            .header("authorization", token.to_owned())
            .body(body)
    };
    client
        .send(publish(publish_body(&meta, &krate), "wrong"))
        .await
        .assert_status(401);
    let bob_token = make_token(&server, "bob", "write:package").await;
    client
        .send(publish(publish_body(&meta, &krate), &bob_token))
        .await
        .assert_status(403);
    let done = client.send(publish(publish_body(&meta, &krate), &token)).await;
    done.assert_status(200);
    assert!(done.json::<Value>()["warnings"]["other"].is_array());
    client
        .send(publish(publish_body(&meta, &krate), &token))
        .await
        .assert_status(409);
    // A truncated body and a bad name are refused with cargo's error shape.
    let bad = client.send(publish(vec![1, 2, 3], &token)).await;
    bad.assert_status(400);
    assert!(bad.json::<Value>()["errors"][0]["detail"].is_string());

    // The sparse index: the paths of cargo for a name of 10 letters and shorter ones.
    let line = client
        .get(&format!("{base}/de/mo/demo_crate"))
        .await
        .assert_status(200)
        .text();
    let entry: Value = serde_json::from_str(line.lines().next().unwrap()).unwrap();
    assert_eq!(entry["name"], "demo_crate");
    assert_eq!(entry["vers"], "0.1.0");
    assert_eq!(entry["cksum"], sha256_hex(&krate));
    assert_eq!(entry["yanked"], false);
    assert_eq!(entry["deps"][0]["req"], "^1");
    assert_eq!(entry["deps"][0]["features"], json!(["derive"]));
    assert_eq!(entry["deps"][1]["name"], "alias");
    assert_eq!(entry["deps"][1]["package"], "real_name");
    assert_eq!(entry["deps"][1]["kind"], "dev");
    assert_eq!(entry["features"]["extra"], json!(["dep:serde"]));
    client
        .get(&format!("{base}/de/mo/unknown"))
        .await
        .assert_status(404);

    let short = json!({"name": "ab", "vers": "1.0.0", "deps": [], "features": {}});
    client
        .send(publish(publish_body(&short, &krate), &token))
        .await
        .assert_status(200);
    client.get(&format!("{base}/2/ab")).await.assert_status(200);
    let three = json!({"name": "abc", "vers": "1.0.0", "deps": [], "features": {}});
    client
        .send(publish(publish_body(&three, &krate), &token))
        .await
        .assert_status(200);
    client.get(&format!("{base}/3/a/abc")).await.assert_status(200);
    let one = json!({"name": "a", "vers": "1.0.0", "deps": [], "features": {}});
    client
        .send(publish(publish_body(&one, &krate), &token))
        .await
        .assert_status(200);
    client.get(&format!("{base}/1/a")).await.assert_status(200);

    // Download.
    let got = client
        .get(&format!("{base}/api/v1/crates/demo_crate/0.1.0/download"))
        .await;
    got.assert_status(200);
    assert_eq!(got.body(), krate.as_slice());

    // Yank and un-yank change the index line.
    let yank = |method: reqwest::Method| {
        client
            .reqwest()
            .request(
                method,
                client.url(&format!("{base}/api/v1/crates/demo_crate/0.1.0/yank")),
            )
            .header("authorization", token.clone())
    };
    let unyank = client
        .reqwest()
        .put(client.url(&format!("{base}/api/v1/crates/demo_crate/0.1.0/unyank")))
        .header("authorization", token.clone());
    client
        .send(yank(reqwest::Method::DELETE))
        .await
        .assert_status(200);
    let line = client.get(&format!("{base}/de/mo/demo_crate")).await.text();
    assert_eq!(
        serde_json::from_str::<Value>(line.lines().next().unwrap()).unwrap()["yanked"],
        true
    );
    client.send(unyank).await.assert_status(200);
    let line = client.get(&format!("{base}/de/mo/demo_crate")).await.text();
    assert_eq!(
        serde_json::from_str::<Value>(line.lines().next().unwrap()).unwrap()["yanked"],
        false
    );

    // Search.
    let found: Value = client.get(&format!("{base}/api/v1/crates?q=demo")).await.json();
    assert_eq!(found["meta"]["total"], 1);
    assert_eq!(found["crates"][0]["max_version"], "0.1.0");
}

#[tokio::test]
async fn private_cargo_registries_ask_for_credentials() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    // A signed-in-only instance answers the config with a challenge.
    cove_core::instance::update_instance_settings(
        server.services(),
        &cove_core::Actor::System,
        cove_core::instance::UpdateInstanceSettings {
            require_sign_in: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let denied = client.get("/api/packages/alice/cargo/config.json").await;
    denied.assert_status(401);
    assert!(denied.header("www-authenticate").is_some());
    get_as(&server, "bob", "/api/packages/alice/cargo/config.json")
        .await
        .assert_status(200);
}
