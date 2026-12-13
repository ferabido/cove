//! The OAuth tools of the `applications` toolset (E03.17) through an MCP client: applications of a user, an
//! organization and the instance, the secret shown once, grants and their revocation.

mod support;

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_core::oauth::{self, AuthorizeRequest, ClientCredentials, DecisionOutcome, TokenRequest};
use cove_core::{Actor, Ctx};
use cove_test::TestServer;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::{connect, create_token, create_user, try_connect};

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

async fn start() -> (TestServer, support::Client) {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "alice", None, false).await;
    create_user(ctx, "bob", None, false).await;
    create_user(ctx, "root", None, true).await;
    let token = create_token(ctx, "alice", "all").await;
    let client = connect(
        &server.url("/mcp?toolsets=applications,organizations"),
        Some(&token),
    )
    .await;
    (server, client)
}

async fn client_of(server: &TestServer, user: &str, scopes: &str) -> support::Client {
    let token = create_token(server.services(), user, scopes).await;
    connect(
        &server.url("/mcp?toolsets=applications,organizations"),
        Some(&token),
    )
    .await
}

fn app_args(name: &str, confidential: bool) -> Value {
    json!({"name": name, "redirect_uris": ["https://client.example/cb"], "confidential": confidential})
}

/// Runs the whole flow in the services for `user` and returns the access token.
async fn connect_application(ctx: &Ctx, user: &str, client_id: &str, secret: Option<&str>) -> String {
    let actor = cove_core::users::user_actor(ctx, &Actor::System, user.into())
        .await
        .unwrap();
    let challenge = Base64UrlUnpadded::encode_string(&Sha256::digest(VERIFIER.as_bytes()));
    let id = oauth::begin_authorization(
        ctx,
        &actor,
        AuthorizeRequest {
            client_id: client_id.to_owned(),
            redirect_uri: Some("https://client.example/cb".to_owned()),
            response_type: Some("code".to_owned()),
            scope: Some("read:user".to_owned()),
            code_challenge: Some(challenge),
            code_challenge_method: Some("S256".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let DecisionOutcome::Approved(code) = oauth::decide_authorization(ctx, &actor, &id, true)
        .await
        .unwrap()
        .outcome
    else {
        panic!("approved")
    };
    let issued = oauth::issue_tokens(
        ctx,
        TokenRequest {
            client: ClientCredentials {
                client_id: Some(client_id.to_owned()),
                client_secret: secret.map(str::to_owned),
            },
            grant_type: "authorization_code".to_owned(),
            code: Some(code.expose().to_owned()),
            redirect_uri: Some("https://client.example/cb".to_owned()),
            code_verifier: Some(VERIFIER.to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    issued.access_token.expose().to_owned()
}

#[tokio::test]
async fn applications_of_a_user() {
    let (server, alice) = start().await;
    let created = alice
        .call("create_oauth_application", app_args("Agent", true))
        .await
        .unwrap();
    let secret = created["secret"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("cove_cs_"));
    assert_eq!(created["already_created"], false);
    let app = &created["application"];
    assert_eq!(app["owner_kind"], "user");
    assert_eq!(app["confidential"], true);
    assert_eq!(app["name"]["untrusted"], true);
    let id = app["id"].as_i64().unwrap();

    // The secret is in no later result.
    let listed = alice.call("list_oauth_applications", json!({})).await.unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert!(!listed.to_string().contains(&secret));

    let public = alice
        .call("create_oauth_application", app_args("CLI", false))
        .await
        .unwrap();
    assert!(public.get("secret").is_none());

    let clash = alice
        .call("create_oauth_application", app_args("agent", true))
        .await
        .unwrap_err();
    assert_eq!(clash["conflict"], "name_taken");
    let bad = alice
        .call(
            "create_oauth_application",
            json!({"name": "x", "redirect_uris": ["http://evil.example/cb"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad["code"], "invalid");

    // Idempotency: a retry returns the application without a secret.
    let mut args = app_args("Once", true);
    args["idempotency_key"] = json!("k1");
    let first = alice
        .call("create_oauth_application", args.clone())
        .await
        .unwrap();
    let again = alice.call("create_oauth_application", args).await.unwrap();
    assert_eq!(again["application"]["id"], first["application"]["id"]);
    assert_eq!(again["already_created"], true);
    assert!(again.get("secret").is_none());

    let updated = alice
        .call(
            "update_oauth_application",
            json!({"application": id, "name": "Renamed", "redirect_uris": ["https://a.example/cb", "https://b.example/cb"]}),
        )
        .await
        .unwrap();
    assert_eq!(updated["name"]["text"], "Renamed");
    assert_eq!(updated["redirect_uris"].as_array().unwrap().len(), 2);

    let rotated = alice
        .call("rotate_oauth_application_secret", json!({"application": id}))
        .await
        .unwrap();
    assert_ne!(rotated["secret"].as_str().unwrap(), secret);
    let none = alice
        .call(
            "rotate_oauth_application_secret",
            json!({"application": public["application"]["id"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(none["code"], "not_found");

    // Deleting needs the name; bob cannot touch alice's.
    let bob = client_of(&server, "bob", "all").await;
    assert_eq!(
        bob.call(
            "delete_oauth_application",
            json!({"application": id, "confirm": "Renamed"})
        )
        .await
        .unwrap_err()["code"],
        "not_found"
    );
    let wrong = alice
        .call(
            "delete_oauth_application",
            json!({"application": id, "confirm": "nope"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["code"], "invalid");
    alice
        .call(
            "delete_oauth_application",
            json!({"application": id, "confirm": "renamed"}),
        )
        .await
        .unwrap();
    assert_eq!(
        alice.call("list_oauth_applications", json!({})).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A token needs the scope.
    let reader = client_of(&server, "alice", "read:user").await;
    assert_eq!(
        reader.call("list_oauth_applications", json!({})).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // A read token does not even see the write tools.
    let names = reader.tool_names().await;
    assert!(names.contains(&"list_oauth_grants".to_owned()));
    assert!(!names.contains(&"create_oauth_application".to_owned()));
    assert!(!names.contains(&"revoke_oauth_grant".to_owned()));
    let nothing = client_of(&server, "alice", "read:issue").await;
    assert!(
        !nothing
            .tool_names()
            .await
            .contains(&"list_oauth_applications".to_owned())
    );
    server.shutdown().await;
}

#[tokio::test]
async fn applications_of_an_organization_and_of_the_instance() {
    let (server, alice) = start().await;
    alice
        .call("create_organization", json!({"name": "acme"}))
        .await
        .unwrap();
    let mut args = app_args("Acme bot", true);
    args["owner"] = json!({"kind": "organization", "name": "acme"});
    let created = alice
        .call("create_oauth_application", args.clone())
        .await
        .unwrap();
    assert_eq!(created["application"]["owner_kind"], "organization");
    let listed = alice
        .call(
            "list_oauth_applications",
            json!({"owner": {"kind": "organization", "name": "ACME"}}),
        )
        .await
        .unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        alice.call("list_oauth_applications", json!({})).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let missing = alice
        .call("create_oauth_application", json!({"name": "x", "redirect_uris": ["https://a.example/cb"], "owner": {"kind": "organization"}}))
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "invalid");
    // A stranger sees and creates nothing for it.
    let bob = client_of(&server, "bob", "all").await;
    assert_eq!(
        bob.call("create_oauth_application", args).await.unwrap_err()["code"],
        "not_found"
    );
    assert_eq!(
        bob.call(
            "list_oauth_applications",
            json!({"owner": {"kind": "organization", "name": "acme"}})
        )
        .await
        .unwrap_err()["code"],
        "not_found"
    );

    // The instance: administrators only.
    let mut instance = app_args("Forge CLI", false);
    instance["owner"] = json!({"kind": "instance"});
    assert_eq!(
        alice
            .call("create_oauth_application", instance.clone())
            .await
            .unwrap_err()["code"],
        "forbidden"
    );
    let root = client_of(&server, "root", "all").await;
    let made = root.call("create_oauth_application", instance).await.unwrap();
    assert_eq!(made["application"]["owner_kind"], "instance");
    assert!(made["application"].get("owner_id").is_none());
    let seen = root
        .call("list_oauth_applications", json!({"owner": {"kind": "instance"}}))
        .await
        .unwrap();
    assert_eq!(seen["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        alice
            .call("list_oauth_applications", json!({"owner": {"kind": "instance"}}))
            .await
            .unwrap_err()["code"],
        "forbidden"
    );
    let bad = root
        .call(
            "list_oauth_applications",
            json!({"owner": {"kind": "instance", "name": "x"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad["code"], "invalid");
    server.shutdown().await;
}

#[tokio::test]
async fn grants_are_listed_and_revoking_one_ends_its_tokens() {
    let (server, alice) = start().await;
    let created = alice
        .call("create_oauth_application", app_args("Agent", false))
        .await
        .unwrap();
    let client_id = created["application"]["client_id"].as_str().unwrap().to_owned();
    let access = connect_application(server.services(), "alice", &client_id, None).await;
    assert!(try_connect(&server.url("/mcp"), Some(&access)).await.is_ok());

    let grants = alice.call("list_oauth_grants", json!({})).await.unwrap();
    let items = grants["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["application_name"]["text"], "Agent");
    assert_eq!(items[0]["scopes"], json!(["read:user"]));
    let grant = items[0]["id"].as_i64().unwrap();

    // Bob has none, cannot see Alice's, and cannot revoke it.
    let bob = client_of(&server, "bob", "all").await;
    assert_eq!(
        bob.call("list_oauth_grants", json!({})).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        bob.call("list_oauth_grants", json!({"user": "alice"}))
            .await
            .unwrap_err()["code"],
        "forbidden"
    );
    assert_eq!(
        bob.call("revoke_oauth_grant", json!({"grant": grant, "confirm": "Agent"}))
            .await
            .unwrap_err()["code"],
        "not_found"
    );
    // The wrong name changes nothing.
    let wrong = alice
        .call("revoke_oauth_grant", json!({"grant": grant, "confirm": "Other"}))
        .await
        .unwrap_err();
    assert_eq!(wrong["code"], "invalid");
    assert!(try_connect(&server.url("/mcp"), Some(&access)).await.is_ok());

    alice
        .call("revoke_oauth_grant", json!({"grant": grant, "confirm": "agent"}))
        .await
        .unwrap();
    assert!(
        try_connect(&server.url("/mcp"), Some(&access)).await.is_err(),
        "the token is invalid at once"
    );
    assert_eq!(
        alice.call("list_oauth_grants", json!({})).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // An administrator lists another user's grants.
    let root = client_of(&server, "root", "all").await;
    assert_eq!(
        root.call("list_oauth_grants", json!({"user": "alice"}))
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    server.shutdown().await;
}
