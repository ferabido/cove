//! E13.6 through a real server: the star button of the repository header (a plain form), the stargazers
//! page, the starred list of a user and what outsiders do not see.

use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::stars;
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx, PageRequest};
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

/// alice owns the public `demo` and the private `secret`.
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
    for (name, visibility) in [("demo", Visibility::Public), ("secret", Visibility::Private)] {
        let input = CreateRepository {
            owner: Some(UserRef::Name("alice".to_owned())),
            name: name.to_owned(),
            visibility,
            ..Default::default()
        };
        repos::create_repository(ctx, &Actor::System, input)
            .await
            .unwrap();
    }
    server
}

#[tokio::test]
async fn the_header_button_stars_and_unstars_without_javascript() {
    let server = world().await;
    let bob = server.client();
    sign_in(&bob, "bob").await;

    let page = bob.get_page("/alice/demo/labels").await;
    page.assert_exists("#repo-stars #star-button");
    assert_eq!(page.text("#star-button"), "Star");
    assert_eq!(page.text("#star-count"), "0");
    assert_eq!(
        page.attr("#star-button", "aria-pressed").as_deref(),
        Some("false")
    );
    let action = page.attr("#repo-stars form", "action").unwrap();
    assert_eq!(action, "/alice/demo/star");
    // The form carries the CSRF token and leads back to the page it was on.
    let back = page.attr("#repo-stars input[name=return_to]", "value").unwrap();
    assert_eq!(back, "/alice/demo/labels");

    let response = bob
        .submit_form("/alice/demo/labels", &action, &[("return_to", &back)])
        .await;
    response.assert_status(303);
    assert_eq!(response.header("location"), Some("/alice/demo/labels"));
    let page = bob.get_page("/alice/demo/labels").await;
    assert_eq!(page.text("#star-button"), "Unstar");
    assert_eq!(page.text("#star-count"), "1");
    assert_eq!(page.attr("#star-button", "aria-pressed").as_deref(), Some("true"));

    // Starring again, as a double click would, changes nothing.
    bob.submit_form("/alice/demo/labels", "/alice/demo/star", &[])
        .await
        .assert_status(303);
    assert_eq!(bob.get_page("/alice/demo/labels").await.text("#star-count"), "1");

    let action = page.attr("#repo-stars form", "action").unwrap();
    assert_eq!(action, "/alice/demo/unstar");
    bob.submit_form("/alice/demo/labels", &action, &[("return_to", &back)])
        .await
        .assert_status(303);
    let page = bob.get_page("/alice/demo/labels").await;
    assert_eq!(page.text("#star-button"), "Star");
    assert_eq!(page.text("#star-count"), "0");

    // A return address on another site is not followed.
    let response = bob
        .submit_form(
            "/alice/demo/labels",
            "/alice/demo/star",
            &[("return_to", "//evil.example/x")],
        )
        .await;
    response.assert_status(303);
    assert_eq!(response.header("location"), Some("/alice/demo/stargazers"));
}

#[tokio::test]
async fn anonymous_visitors_see_the_count_but_no_button() {
    let server = world().await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    alice
        .submit_form("/alice/demo/labels", "/alice/demo/star", &[])
        .await
        .assert_status(303);

    let visitor = server.client();
    let page = visitor.get_page("/alice/demo/labels").await;
    page.assert_missing("#star-button");
    assert_eq!(page.text("#star-count"), "1");
    // Posting without a session is refused.
    let response = visitor.post_form("/alice/demo/star", &[("return_to", "/")]).await;
    assert!(matches!(response.status(), 401 | 403), "{}", response.status());
}

#[tokio::test]
async fn the_stargazers_page_lists_who_starred_and_hides_private_repositories() {
    let server = world().await;
    let alice = server.client();
    let bob = server.client();
    sign_in(&alice, "alice").await;
    sign_in(&bob, "bob").await;
    for client in [&alice, &bob] {
        client
            .submit_form("/alice/demo/labels", "/alice/demo/star", &[])
            .await
            .assert_status(303);
    }
    alice
        .submit_form("/alice/secret/labels", "/alice/secret/star", &[])
        .await
        .assert_status(303);

    let page = bob.get_page("/alice/demo/stargazers").await;
    page.assert_exists("#repo-header");
    let mut names = page.texts("#stargazer-list .list-title");
    names.sort();
    assert_eq!(names, ["alice", "bob"]);
    assert!(
        page.attr("#stargazer-list .list-title", "href")
            .unwrap()
            .ends_with("/-/stars")
    );

    // The private repository: its stargazers, its star form and its header do not exist for bob.
    bob.get("/alice/secret/stargazers").await.assert_status(404);
    bob.submit_form("/alice/demo/labels", "/alice/secret/star", &[])
        .await
        .assert_status(404);
    let page = alice.get_page("/alice/secret/stargazers").await;
    assert_eq!(page.texts("#stargazer-list .list-title"), ["alice"]);
    let anonymous = server.client().get("/alice/secret/stargazers").await;
    assert_ne!(anonymous.status(), 200);
}

#[tokio::test]
async fn the_starred_page_shows_what_the_viewer_may_read() {
    let server = world().await;
    let alice = server.client();
    let bob = server.client();
    sign_in(&alice, "alice").await;
    sign_in(&bob, "bob").await;
    bob.submit_form("/alice/demo/labels", "/alice/demo/star", &[])
        .await
        .assert_status(303);
    for repo in ["demo", "secret"] {
        alice
            .submit_form("/alice/demo/labels", &format!("/alice/{repo}/star"), &[])
            .await
            .assert_status(303);
    }
    let own = alice.get_page("/alice/-/stars").await;
    let mut shown = own.texts("#starred-list .list-title");
    shown.sort();
    assert_eq!(shown, ["alice/demo", "alice/secret"]);
    let others = bob.get_page("/alice/-/stars").await;
    assert_eq!(others.texts("#starred-list .list-title"), ["alice/demo"]);
    assert!(others.text("h1").contains("alice"));
    assert_eq!(
        bob.get_page("/bob/-/stars")
            .await
            .texts("#starred-list .list-title"),
        ["alice/demo"]
    );
    server
        .client()
        .get_page("/root/-/stars")
        .await
        .assert_exists("#empty");
    bob.get("/nobody/-/stars").await.assert_status(404);

    // The dashboard links to the own list and sorts by stars.
    let dashboard = alice.get_page("/").await;
    assert_eq!(
        dashboard.attr("#starred-link", "href").as_deref(),
        Some("/alice/-/stars")
    );
    dashboard.assert_exists("select[name=sort] option[value=stars-desc]");
    let sorted = alice.get_page("/?sort=stars-desc").await;
    assert_eq!(
        sorted.texts(".dashboard-list .list-title"),
        ["alice/demo", "alice/secret"]
    );

    // The pages need only what the service gives: the list is paged by cursor.
    let page = stars::list_starred_repositories(
        server.services(),
        &Actor::System,
        UserRef::Name("alice".into()),
        PageRequest::first().with_limit(1),
    )
    .await
    .unwrap();
    assert!(page.next_cursor.is_some());
}
