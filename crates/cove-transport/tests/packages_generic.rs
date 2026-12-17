//! Generic packages over HTTP (E23.3): upload, download and delete the way `curl` does, quotas, names.

use cove_core::users::CreateUser;
use cove_core::{Actor, users};
use cove_test::TestServer;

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

#[tokio::test]
async fn generic_files_round_trip_like_curl() {
    let server = TestServer::start().await;
    make_user(&server, "alice").await;
    make_user(&server, "bob").await;
    let client = server.client();
    let url = "/api/packages/alice/generic/tool/1.0/tool.bin";
    let content: Vec<u8> = (0..3_000_000_u32).map(|i| (i % 251) as u8).collect();

    // Anonymous and foreign uploads are refused; the challenge asks for credentials.
    let anonymous = client
        .send(client.reqwest().put(client.url(url)).body(content.clone()))
        .await;
    anonymous.assert_status(401);
    assert!(anonymous.header("www-authenticate").unwrap().starts_with("Basic"));
    let foreign = client
        .send(
            client
                .reqwest()
                .put(client.url(url))
                .basic_auth("bob", Some(PASSWORD))
                .body("x"),
        )
        .await;
    foreign.assert_status(403);

    // curl --user alice:... --upload-file
    client
        .send(
            client
                .reqwest()
                .put(client.url(url))
                .basic_auth("alice", Some(PASSWORD))
                .header("content-type", "application/x-test")
                .body(content.clone()),
        )
        .await
        .assert_status(201);
    // The same file again is a conflict.
    client
        .send(
            client
                .reqwest()
                .put(client.url(url))
                .basic_auth("alice", Some(PASSWORD))
                .body("y"),
        )
        .await
        .assert_status(409);
    // Public owners are readable without credentials.
    let got = client.get(url).await;
    got.assert_status(200);
    assert_eq!(got.body(), content.as_slice());
    assert_eq!(got.header("content-type"), Some("application/x-test"));
    assert!(got.header("content-disposition").unwrap().contains("tool.bin"));
    client
        .get("/api/packages/alice/generic/tool/1.0/missing")
        .await
        .assert_status(404);
    client
        .get("/api/packages/nobody/generic/tool/1.0/tool.bin")
        .await
        .assert_status(404);

    // Only the owner deletes.
    client
        .send(
            client
                .reqwest()
                .delete(client.url(url))
                .basic_auth("bob", Some(PASSWORD)),
        )
        .await
        .assert_status(403);
    client
        .send(
            client
                .reqwest()
                .delete(client.url(url))
                .basic_auth("alice", Some(PASSWORD)),
        )
        .await
        .assert_status(204);
    client.get(url).await.assert_status(404);
}

#[tokio::test]
async fn generic_uploads_respect_the_quota_and_the_name_rules() {
    let server = TestServer::start().await;
    make_user(&server, "alice").await;
    make_user(&server, "bob").await;
    let ctx = server.services();
    cove_core::packages::set_quota(ctx, &Actor::System, "alice", 10)
        .await
        .unwrap();
    let client = server.client();
    let put = |name: &str, body: &'static str| {
        client
            .reqwest()
            .put(client.url(&format!("/api/packages/alice/generic/t/1/{name}")))
            .basic_auth("alice", Some(PASSWORD))
            .body(body)
    };
    client.send(put("a", "123456")).await.assert_status(201);
    // The same content again costs nothing; other content over the quota is refused.
    client.send(put("b", "123456")).await.assert_status(201);
    client.send(put("c", "abcdefgh")).await.assert_status(413);
    client
        .get("/api/packages/alice/generic/t/1/c")
        .await
        .assert_status(404);
    // Invalid names are 400.
    client
        .send(
            client
                .reqwest()
                .put(client.url("/api/packages/alice/generic/bad%20name/1/a"))
                .basic_auth("alice", Some(PASSWORD))
                .body("x"),
        )
        .await
        .assert_status(400);
    // Wrong credentials are 401, not 403.
    client
        .send(
            client
                .reqwest()
                .put(client.url("/api/packages/alice/generic/t/2/a"))
                .basic_auth("alice", Some("nope"))
                .body("x"),
        )
        .await
        .assert_status(401);
}
