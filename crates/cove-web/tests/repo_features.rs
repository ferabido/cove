//! E05.22 through a real server: the features page of a repository, and a unit that is off is absent.

use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx};
use cove_test::{TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";

async fn user(ctx: &Ctx, name: &str) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
}

async fn sign_in(server: &TestServer, login: &str) -> TestClient {
    let client = server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
    client
}

async fn world() -> TestServer {
    let server = TestServer::start().await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    for name in ["alice", "bob"] {
        user(ctx, name).await;
    }
    let input = CreateRepository {
        owner: Some(UserRef::Name("alice".to_owned())),
        name: "demo".to_owned(),
        visibility: Visibility::Public,
        ..Default::default()
    };
    repos::create_repository(ctx, &Actor::System, input)
        .await
        .unwrap();
    server
}

#[tokio::test]
async fn the_owner_switches_units_off_and_they_vanish_from_the_pages() {
    let server = world().await;
    let alice = sign_in(&server, "alice").await;
    let bob = sign_in(&server, "bob").await;

    let page = alice.get_page("/alice/demo/settings/features").await;
    page.assert_exists("#features-form");
    page.assert_exists("input[name=issues][checked]");
    page.assert_exists("input[name=pulls][checked]");
    page.assert_exists("a.tab[href=\"/alice/demo/settings/features\"]");
    // Strangers do not get the page, and no tab.
    bob.get("/alice/demo/settings/features").await.assert_status(403);
    bob.get_page("/alice/demo/stargazers")
        .await
        .assert_missing("a.tab[href=\"/alice/demo/settings/features\"]");

    // Everything but wiki and releases off (a box that is absent is off).
    let saved = alice
        .submit_form(
            "/alice/demo/settings/features",
            "/alice/demo/settings/features",
            &[("style", "merge"), ("default_style", "merge")],
        )
        .await;
    saved.assert_status(303);
    let page = alice.get_page("/alice/demo/settings/features?saved=1").await;
    page.assert_exists("#saved");
    page.assert_missing("input[name=issues][checked]");
    for client in [&alice, &bob] {
        client.get("/alice/demo/issues").await.assert_status(404);
        client.get("/alice/demo/pulls").await.assert_status(404);
        let labels = client.get_page("/alice/demo/stargazers").await;
        labels.assert_missing("a.tab[href=\"/alice/demo/issues\"]");
        labels.assert_missing("a.tab[href=\"/alice/demo/pulls\"]");
    }

    // A form without a merge style is refused and changes nothing.
    let refused = alice
        .submit_form(
            "/alice/demo/settings/features",
            "/alice/demo/settings/features",
            &[("issues", "1"), ("pulls", "1")],
        )
        .await;
    refused.assert_status(422);
    alice.get("/alice/demo/issues").await.assert_status(404);

    // On again.
    alice
        .submit_form(
            "/alice/demo/settings/features",
            "/alice/demo/settings/features",
            &[
                ("issues", "1"),
                ("pulls", "1"),
                ("style", "squash"),
                ("style", "merge"),
                ("default_style", "squash"),
            ],
        )
        .await
        .assert_status(303);
    bob.get("/alice/demo/issues").await.assert_status(200);
    let page = alice.get_page("/alice/demo/settings/features").await;
    page.assert_exists("#default-style option[value=squash][selected]");
}
