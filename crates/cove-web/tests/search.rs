//! E16.1 through a real server: the search page with tabs, qualifiers and what outsiders do not see.

use cove_core::issues::{self, CreateIssue};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx, Scopes};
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

/// The actor of a user, through a token with every scope.
async fn actor(ctx: &Ctx, name: &str, token: &str) -> Actor {
    let created = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name(name.to_owned())),
            name: token.into(),
            scopes: Scopes::parse("all").unwrap(),
            ..CreateToken::default()
        },
    )
    .await
    .unwrap();
    tokens::authenticate_token(ctx, created.secret.expose())
        .await
        .unwrap()
}

/// alice owns the public `demo` and the private `secret`, each with a crash issue.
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
    let alice = actor(ctx, "alice", "world").await;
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
        for title in ["Crash on start", "Slow start"] {
            let issue = CreateIssue {
                repo: RepoRef::name("alice", name),
                title: title.to_owned(),
                body: String::new(),
            };
            issues::create_issue(ctx, &alice, issue).await.unwrap();
        }
    }
    server
}

#[tokio::test]
async fn an_empty_query_shows_the_syntax_help() {
    let server = world().await;
    let page = server.client().get_page("/search").await;
    page.assert_exists("#search-form input[name=q]");
    page.assert_exists(".search-help");
    page.assert_exists(".tabs .tab");
}

#[tokio::test]
async fn the_overview_has_sections_and_the_tabs_page() {
    let server = world().await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let page = alice.get_page("/search?q=crash").await;
    assert_eq!(page.count(".search-section .list li"), 2);
    let titles = page.texts(".search-section .list-title");
    assert!(titles.iter().all(|t| t == "Crash on start"));

    let tab = alice.get_page("/search?q=crash&kind=issues").await;
    assert_eq!(tab.count(".list li"), 2);
    // Qualifiers go through the same page.
    let one = alice
        .get_page("/search?q=crash+repo%3Aalice%2Fdemo&kind=issues")
        .await;
    assert_eq!(one.count(".list li"), 1);
    assert!(
        one.attr(".list-title", "href")
            .unwrap()
            .starts_with("/alice/demo/issues/")
    );
    let none = alice.get_page("/search?q=nothing-like-this&kind=issues").await;
    none.assert_exists("#empty");
}

#[tokio::test]
async fn private_repositories_do_not_show_to_outsiders() {
    let server = world().await;
    let bob = server.client();
    sign_in(&bob, "bob").await;
    for client in [&bob, &server.client()] {
        let page = client.get_page("/search?q=crash&kind=issues").await;
        assert_eq!(page.count(".list li"), 1);
        assert!(page.html(".list").iter().all(|h| !h.contains("alice/secret")));
        let named = client
            .get_page("/search?q=crash+repo%3Aalice%2Fsecret&kind=issues")
            .await;
        named.assert_exists("#empty");
        let repos = client.get_page("/search?q=secret&kind=repositories").await;
        repos.assert_exists("#empty");
    }
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let mine = alice.get_page("/search?q=secret&kind=repositories").await;
    assert_eq!(mine.count(".list li"), 1);
}

#[tokio::test]
async fn the_page_pages_with_a_cursor() {
    let server = world().await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    // Twenty issues of one repository: the page size is 20, so a second page exists.
    let ctx = server.services();
    let alice_actor = actor(ctx, "alice", "paging").await;
    for n in 0..21 {
        let issue = CreateIssue {
            repo: RepoRef::name("alice", "demo"),
            title: format!("Extra {n}"),
            body: String::new(),
        };
        issues::create_issue(ctx, &alice_actor, issue).await.unwrap();
    }
    let first = alice.get_page("/search?q=extra&kind=issues").await;
    assert_eq!(first.count(".list li"), 20);
    let next = first.attr("#next-page", "href").unwrap();
    let second = alice.get_page(&next).await;
    assert_eq!(second.count(".list li"), 1);
    second.assert_exists("#pager");
}
