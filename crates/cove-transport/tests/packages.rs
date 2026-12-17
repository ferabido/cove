//! The container registry over HTTP (E23.2) the way `docker` uses it: token flow, chunked and monolithic
//! uploads, mounts, manifests, tags, deletes.

use cove_core::users::CreateUser;
use cove_core::{Actor, users};
use cove_test::{TestClient, TestServer};
use sha2::{Digest, Sha256};

const PASSWORD: &str = "Tr0ub4dor&3";

async fn make_user(server: &TestServer, name: &str) {
    users::create_user(
        server.services(),
        &Actor::System,
        CreateUser {
            name: name.into(),
            email: format!("{name}@example.com"),
            password: Some(PASSWORD.into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

fn digest(bytes: &[u8]) -> String {
    format!(
        "sha256:{}",
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

fn manifest(config: &str, layer: &str, layer_size: usize) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": config, "size": 2},
        "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": layer, "size": layer_size}],
    }))
    .unwrap()
}

async fn bearer(client: &TestClient) -> String {
    let response = client
        .send(
            client
                .reqwest()
                .get(client.url("/v2/token"))
                .basic_auth("alice", Some(PASSWORD)),
        )
        .await;
    response.assert_status(200);
    let body: serde_json::Value = response.json();
    body["token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn the_container_registry_pushes_and_pulls_like_docker() {
    let server = TestServer::start().await;
    make_user(&server, "alice").await;
    let client = server.client();

    // The version check asks for a token; the challenge names the realm.
    let check = client.get("/v2/").await;
    check.assert_status(401);
    assert_eq!(
        check.header("docker-distribution-api-version"),
        Some("registry/2.0")
    );
    let challenge = check.header("www-authenticate").unwrap();
    assert!(challenge.starts_with("Bearer realm=\""), "{challenge}");
    assert!(challenge.contains("/v2/token\""));
    // Wrong credentials get no token.
    client
        .send(
            client
                .reqwest()
                .get(client.url("/v2/token"))
                .basic_auth("alice", Some("wrong")),
        )
        .await
        .assert_status(401);
    let token = bearer(&client).await;
    client
        .send(client.reqwest().get(client.url("/v2/")).bearer_auth(&token))
        .await
        .assert_status(200);

    // Chunked upload: start, two patches, finish.
    let layer: Vec<u8> = (0..300_000_u32).map(|i| (i % 253) as u8).collect();
    let layer_digest = digest(&layer);
    let start = client
        .send(
            client
                .reqwest()
                .post(client.url("/v2/alice/app/blobs/uploads/"))
                .bearer_auth(&token),
        )
        .await;
    start.assert_status(202);
    let location = start.header("location").unwrap().to_owned();
    assert!(location.starts_with("/v2/alice/app/blobs/uploads/"));
    assert_eq!(start.header("range"), Some("0-0"));
    let (first, second) = layer.split_at(100_000);
    let patch = client
        .send(
            client
                .reqwest()
                .patch(client.url(&location))
                .bearer_auth(&token)
                .header("content-range", "0-99999")
                .body(first.to_vec()),
        )
        .await;
    patch.assert_status(202);
    assert_eq!(patch.header("range"), Some("0-99999"));
    // A chunk that does not continue where the upload stands is refused.
    client
        .send(
            client
                .reqwest()
                .patch(client.url(&location))
                .bearer_auth(&token)
                .header("content-range", "0-5")
                .body("abcdef"),
        )
        .await
        .assert_status(416);
    let status = client
        .send(client.reqwest().get(client.url(&location)).bearer_auth(&token))
        .await;
    status.assert_status(204);
    assert_eq!(status.header("range"), Some("0-99999"));
    let done = client
        .send(
            client
                .reqwest()
                .put(client.url(&format!("{location}?digest={layer_digest}")))
                .bearer_auth(&token)
                .body(second.to_vec()),
        )
        .await;
    done.assert_status(201);
    assert_eq!(done.header("docker-content-digest"), Some(layer_digest.as_str()));

    // A wrong digest is refused with the OCI error body.
    let again = client
        .send(
            client
                .reqwest()
                .post(client.url("/v2/alice/app/blobs/uploads/"))
                .bearer_auth(&token),
        )
        .await;
    let bad = client
        .send(
            client
                .reqwest()
                .put(client.url(&format!(
                    "{}?digest={}",
                    again.header("location").unwrap(),
                    digest(b"other")
                )))
                .bearer_auth(&token)
                .body("abc"),
        )
        .await;
    bad.assert_status(400);
    let body: serde_json::Value = bad.json();
    assert_eq!(body["errors"][0]["code"], "DIGEST_INVALID");

    // Monolithic upload of the config.
    let config = b"{}".to_vec();
    let config_digest = digest(&config);
    client
        .send(
            client
                .reqwest()
                .post(client.url(&format!("/v2/alice/app/blobs/uploads/?digest={config_digest}")))
                .bearer_auth(&token)
                .body(config.clone()),
        )
        .await
        .assert_status(201);

    // HEAD and GET of a blob; anonymous pulls of a public owner work after the token flow.
    let head = client
        .send(
            client
                .reqwest()
                .head(client.url(&format!("/v2/alice/app/blobs/{layer_digest}")))
                .bearer_auth(&token),
        )
        .await;
    head.assert_status(200);
    assert_eq!(head.header("content-length"), Some("300000"));
    // The manifest names the blobs.
    let pushed = manifest(&config_digest, &layer_digest, layer.len());
    let put = client
        .send(
            client
                .reqwest()
                .put(client.url("/v2/alice/app/manifests/v1"))
                .bearer_auth(&token)
                .header("content-type", "application/vnd.oci.image.manifest.v1+json")
                .body(pushed.clone()),
        )
        .await;
    put.assert_status(201);
    let manifest_digest = digest(&pushed);
    assert_eq!(
        put.header("docker-content-digest"),
        Some(manifest_digest.as_str())
    );
    client
        .send(
            client
                .reqwest()
                .put(client.url("/v2/alice/app/manifests/latest"))
                .bearer_auth(&token)
                .header("content-type", "application/vnd.oci.image.manifest.v1+json")
                .body(pushed.clone()),
        )
        .await
        .assert_status(201);

    // Pull without credentials (a public owner).
    let anon_token: serde_json::Value = client.get("/v2/token").await.json();
    let anon = anon_token["token"].as_str().unwrap().to_owned();
    let pulled = client
        .send(
            client
                .reqwest()
                .get(client.url(&format!("/v2/alice/app/manifests/{manifest_digest}")))
                .bearer_auth(&anon)
                .header("accept", "application/vnd.oci.image.manifest.v1+json"),
        )
        .await;
    pulled.assert_status(200);
    assert_eq!(pulled.body(), pushed.as_slice());
    assert_eq!(
        pulled.header("content-type"),
        Some("application/vnd.oci.image.manifest.v1+json")
    );
    let blob = client
        .send(
            client
                .reqwest()
                .get(client.url(&format!("/v2/alice/app/blobs/{layer_digest}")))
                .bearer_auth(&anon),
        )
        .await;
    assert_eq!(blob.body(), layer.as_slice());
    // An anonymous push is asked to authenticate.
    client
        .send(
            client
                .reqwest()
                .post(client.url("/v2/alice/app/blobs/uploads/"))
                .bearer_auth(&anon),
        )
        .await
        .assert_status(401);

    // Tags, with paging; the catalog.
    let tags: serde_json::Value = client
        .send(
            client
                .reqwest()
                .get(client.url("/v2/alice/app/tags/list?n=1"))
                .bearer_auth(&anon),
        )
        .await
        .json();
    assert_eq!(tags["name"], "alice/app");
    assert_eq!(tags["tags"], serde_json::json!(["latest"]));
    let page = client
        .send(
            client
                .reqwest()
                .get(client.url("/v2/alice/app/tags/list?n=1"))
                .bearer_auth(&anon),
        )
        .await;
    assert!(page.header("link").unwrap().contains("last=latest"));
    let catalog: serde_json::Value = client
        .send(
            client
                .reqwest()
                .get(client.url("/v2/_catalog"))
                .bearer_auth(&anon),
        )
        .await
        .json();
    assert_eq!(catalog["repositories"], serde_json::json!(["alice/app"]));

    // A blob mount into another image of the owner needs no upload.
    let mounted = client
        .send(
            client
                .reqwest()
                .post(client.url(&format!(
                    "/v2/alice/other/blobs/uploads/?mount={layer_digest}&from=alice/app"
                )))
                .bearer_auth(&token),
        )
        .await;
    mounted.assert_status(201);
    assert_eq!(
        mounted.header("location").unwrap(),
        format!("/v2/alice/other/blobs/{layer_digest}")
    );

    // Deleting: a referenced blob stays, the manifest goes with its tags, then the blob can go.
    client
        .send(
            client
                .reqwest()
                .delete(client.url(&format!("/v2/alice/app/blobs/{layer_digest}")))
                .bearer_auth(&token),
        )
        .await
        .assert_status(405);
    client
        .send(
            client
                .reqwest()
                .delete(client.url(&format!("/v2/alice/app/manifests/{manifest_digest}")))
                .bearer_auth(&token),
        )
        .await
        .assert_status(202);
    client
        .send(
            client
                .reqwest()
                .get(client.url("/v2/alice/app/manifests/v1"))
                .bearer_auth(&token),
        )
        .await
        .assert_status(404);
    client
        .send(
            client
                .reqwest()
                .delete(client.url(&format!("/v2/alice/app/blobs/{layer_digest}")))
                .bearer_auth(&token),
        )
        .await
        .assert_status(202);
    // Unknown image.
    let missing = client
        .send(
            client
                .reqwest()
                .get(client.url("/v2/alice/nothing/manifests/x"))
                .bearer_auth(&token),
        )
        .await;
    missing.assert_status(404);
    let body: serde_json::Value = missing.json();
    assert_eq!(body["errors"][0]["code"], "NAME_UNKNOWN");
}
