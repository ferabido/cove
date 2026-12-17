//! E17.7 through a real server: following from a profile, the lists, topics in the settings and the
//! discovery by topic.

use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::users::{self, CreateUser, Password};
use cove_core::{Actor, Ctx};
use cove_test::{TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";

async fn user(ctx: &Ctx, name: &str) -> Actor {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    let created = users::create_user(ctx, &Actor::System, input).await.unwrap();
    users::user_actor(ctx, &Actor::System, created.id.into())
        .await
        .unwrap()
}

async fn sign_in(client: &TestClient, login: &str) {
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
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
    let alice = user(ctx, "alice").await;
    user(ctx, "bob").await;
    for (name, visibility) in [("demo", Visibility::Public), ("secret", Visibility::Private)] {
        let input = CreateRepository {
            name: name.to_owned(),
            visibility,
            ..Default::default()
        };
        repos::create_repository(ctx, &alice, input).await.unwrap();
    }
    server
}

#[tokio::test]
async fn a_profile_can_be_followed_and_unfollowed_with_plain_forms() {
    let server = world().await;
    let bob = server.client();
    sign_in(&bob, "bob").await;
    let page = bob.get_page("/alice").await;
    assert_eq!(page.text("#follow-button"), "Follow");
    assert_eq!(page.text("#followers-link"), "0 followers");
    bob.submit_form("/alice", "/alice/-/follow", &[("return_to", "/alice")])
        .await
        .assert_status(303);
    let page = bob.get_page("/alice").await;
    assert_eq!(page.text("#follow-button"), "Unfollow");
    assert_eq!(page.text("#followers-link"), "1 follower");
    let list = bob.get_page("/alice/-/followers").await;
    list.assert_count("#people-list li", 1);
    assert!(list.text("#people-list").contains("bob"));
    bob.get_page("/bob/-/following")
        .await
        .assert_count("#people-list li", 1);
    // Nobody follows themself: the page has no button on one's own profile.
    bob.get_page("/bob").await.assert_missing("#follow-button");
    bob.submit_form("/alice", "/alice/-/unfollow", &[("return_to", "/alice")])
        .await
        .assert_status(303);
    bob.get_page("/alice/-/followers").await.assert_exists("#empty");
    // Anonymous visitors see the lists but no button.
    let anonymous = server.client();
    anonymous
        .get_page("/alice")
        .await
        .assert_missing("#follow-button");
}

#[tokio::test]
async fn topics_are_set_in_the_settings_and_found_in_explore() {
    let server = world().await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    alice
        .submit_form(
            "/alice/demo/settings",
            "/alice/demo/settings/topics",
            &[("topics", "Rust cli")],
        )
        .await
        .assert_status(303);
    let page = alice.get_page("/alice/demo/settings").await;
    assert_eq!(page.attr("#g-topics", "value").as_deref(), Some("cli rust"));
    // An invalid topic shows an error and keeps the text.
    let refused = alice
        .submit_form(
            "/alice/demo/settings",
            "/alice/demo/settings/topics",
            &[("topics", "-bad")],
        )
        .await;
    refused.assert_status(422);
    let bob = server.client();
    sign_in(&bob, "bob").await;
    let topics = bob.get_page("/explore/topics").await;
    topics.assert_count("#topic-list li", 2);
    assert!(topics.text("#topic-list").contains("1 repository"));
    let found = bob.get_page("/explore/repos?topic=rust").await;
    found.assert_count("#explore-list li", 1);
    found.assert_exists("#topic-filter");
    bob.get_page("/explore/repos?topic=none")
        .await
        .assert_exists("#empty");
    // Bob cannot reach the settings.
    bob.get("/alice/demo/settings").await.assert_status(403);
}
