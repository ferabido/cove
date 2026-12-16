//! E17.5 through a real server: the activity feed of the signed-in user and what outsiders do not see.

use cove_core::issues::{self, CreateIssue};
use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::users::{self, CreateUser, Password, UserRef};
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
    users::user_actor(ctx, &Actor::System, UserRef::Id(created.id))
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
        let repo = repos::create_repository(ctx, &alice, input).await.unwrap();
        issues::create_issue(
            ctx,
            &alice,
            CreateIssue {
                repo: repo.id.into(),
                title: format!("Issue of {name}"),
                body: String::new(),
            },
        )
        .await
        .unwrap();
    }
    server
}

#[tokio::test]
async fn the_feed_shows_what_the_viewer_may_see() {
    let server = world().await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let page = alice.get_page("/-/activity").await;
    page.assert_count("#activity-feed li.activity-item", 4);
    assert!(page.text("#activity-feed").contains("Issue of secret"));
    assert!(page.text("#activity-feed").contains("opened issue"));
    // The dashboard links to it.
    alice.get_page("/").await.assert_exists("#activity-link");

    // Bob owns nothing and watches nothing: his feed is empty, and never shows alice's private work.
    let bob = server.client();
    sign_in(&bob, "bob").await;
    let page = bob.get_page("/-/activity").await;
    page.assert_exists("#empty");
    assert!(!page.text("main").contains("secret"));

    // Anonymous visitors are sent to sign in.
    server.client().get("/-/activity").await.assert_status(303);
}

#[tokio::test]
async fn the_feed_is_in_german_and_pages_with_a_cursor() {
    let server = world().await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let response = alice
        .send(
            alice
                .reqwest()
                .get(alice.url("/-/activity"))
                .header("accept-language", "de"),
        )
        .await;
    response.assert_status(200);
    let page = response.page();
    assert_eq!(page.text("h1"), "Aktivität");
    assert!(page.text("#activity-feed").contains("öffnete Issue"));
    // A broken cursor shows the first page.
    alice
        .get_page("/-/activity?cursor=garbage")
        .await
        .assert_count("#activity-feed li.activity-item", 4);
}

#[tokio::test]
async fn the_profile_has_a_heatmap_an_activity_tab_and_a_starred_tab() {
    let server = world().await;
    let bob = server.client();
    sign_in(&bob, "bob").await;
    // Bob sees alice's public action only: one repository and its issue.
    let page = bob.get_page("/alice").await;
    page.assert_exists("#heatmap");
    assert!(
        page.text("#heatmap-total").starts_with("2 contributions"),
        "{}",
        page.text("#heatmap-total")
    );
    page.assert_exists("#tab-overview[aria-current=page]");
    let page = bob.get_page("/alice?tab=activity").await;
    page.assert_exists("#tab-activity[aria-current=page]");
    page.assert_count("#activity-feed li.activity-item", 2);
    assert!(!page.text("#activity-feed").contains("secret"));
    bob.get_page("/alice?tab=starred")
        .await
        .assert_exists("#repo-list");
    // The links of the tabs lead to the tabs.
    let page = bob.get_page("/alice").await;
    assert_eq!(
        page.attr("#tab-activity", "href").as_deref(),
        Some("/alice?tab=activity")
    );
}
