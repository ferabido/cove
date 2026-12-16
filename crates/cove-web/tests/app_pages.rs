//! E08.5 through a real server: the dashboard with filter, sort and cursor pages, the new repository
//! form and the query budgets.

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

async fn repo(ctx: &Ctx, owner: &str, name: &str, visibility: Visibility) {
    let input = CreateRepository {
        owner: Some(UserRef::Name(owner.to_owned())),
        name: name.to_owned(),
        description: Some(format!("The {name} repository")),
        visibility,
        ..Default::default()
    };
    repos::create_repository(ctx, &Actor::System, input)
        .await
        .unwrap();
}

async fn sign_in(client: &TestClient, login: &str) {
    let out = client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await;
    out.assert_status(303);
}

/// A server with an administrator, so the setup is over.
async fn instance_with_users() -> TestServer {
    let server = TestServer::start().await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    user(ctx, "alice").await;
    server
}

#[tokio::test]
async fn the_dashboard_lists_filters_sorts_and_pages_the_users_repositories() {
    let server = instance_with_users().await;
    let ctx = server.services();
    for name in ["delta", "alpha", "charlie", "bravo"] {
        repo(ctx, "alice", name, Visibility::Private).await;
    }
    repo(ctx, "root", "rootonly", Visibility::Public).await;
    let client = server.client();

    // Anonymous visitors: a sign-in prompt and the public repositories.
    let anonymous = client.get_page("/").await;
    anonymous
        .assert_exists("#welcome #sign-in-prompt")
        .assert_count("#repo-list li", 1);
    assert_eq!(
        anonymous.attr("#sign-in-prompt", "href").unwrap(),
        "/user/login?redirect_to=%2F"
    );
    anonymous.assert_missing("#new-repository");

    sign_in(&client, "alice").await;
    let page = client.get_page("/").await;
    assert_eq!(
        page.texts("#repo-list .list-title"),
        ["alice/alpha", "alice/bravo", "alice/charlie", "alice/delta"]
    );
    page.assert_exists("#new-repository")
        .assert_exists("form#repo-filter[data-swap=repo-list]")
        .assert_missing("#next-page")
        .assert_count("#repo-list .badge-warning", 4);

    // Filter, sort and the state in the URL.
    let page = client.get_page("/?q=ar&sort=name-desc").await;
    assert_eq!(page.texts("#repo-list .list-title"), ["alice/charlie"]);
    assert_eq!(
        page.attr("#repo-filter input[name=q]", "value").as_deref(),
        Some("ar")
    );
    assert_eq!(
        page.attr("select[name=sort] option[selected]", "value")
            .as_deref(),
        Some("name-desc")
    );
    let page = client.get_page("/?sort=name-desc").await;
    assert_eq!(page.texts("#repo-list .list-title")[0], "alice/delta");
    let page = client.get_page("/?q=zzz").await;
    page.assert_exists("#empty a[href='/']")
        .assert_missing("#repo-list li");

    // Cursor pages: 21 repositories, 20 on the first page.
    for i in 0..17 {
        repo(ctx, "alice", &format!("extra{i:02}"), Visibility::Internal).await;
    }
    let first = client.get_page("/").await;
    first
        .assert_count("#repo-list li", 20)
        .assert_missing("#pager a[href^='/?'] + a:first-child");
    let next = first.attr("#next-page", "href").expect("a next page");
    assert!(next.starts_with("/?cursor="), "{next}");
    let second = client.get_page(&next).await;
    second
        .assert_count("#repo-list li", 1)
        .assert_exists("#pager a[href='/']")
        .assert_missing("#next-page");
    // A broken cursor shows the first page.
    client
        .get_page("/?cursor=garbage")
        .await
        .assert_count("#repo-list li", 20);
}

#[tokio::test]
async fn pages_stay_within_the_query_budget() {
    let server = instance_with_users().await;
    for name in ["a1", "a2", "a3"] {
        repo(server.services(), "alice", name, Visibility::Public).await;
    }
    // The notification fan-out of the new repositories runs in the background: let it finish first.
    server.services().events().wait_idle().await;
    let client = server.client();
    let (_, anonymous) = server.count_queries(client.get("/")).await;
    assert!(anonymous <= 3, "anonymous dashboard: {anonymous} queries");
    sign_in(&client, "alice").await;
    for (path, budget) in [("/", 8), ("/?q=a&sort=updated-desc", 8), ("/repo/new", 7)] {
        let (response, queries) = server.count_queries(client.get(path)).await;
        response.assert_status(200);
        assert!(queries <= budget, "{path}: {queries} queries, budget {budget}");
    }
    // More repositories do not mean more queries. (+1 since E13.7: the unread counter in the header; +2 since
    // E05.21: the organizations of the context switcher and the transfers waiting.)
    for i in 0..10 {
        repo(
            server.services(),
            "alice",
            &format!("more{i}"),
            Visibility::Public,
        )
        .await;
    }
    server.services().events().wait_idle().await;
    let (_, queries) = server.count_queries(client.get("/")).await;
    assert!(queries <= 8, "{queries}");
}

#[tokio::test]
async fn the_new_repository_form_creates_repositories_and_shows_field_errors() {
    let server = instance_with_users().await;
    let ctx = server.services();
    repo(ctx, "alice", "taken", Visibility::Private).await;
    cove_core::orgs::create_organization(
        ctx,
        &Actor::System,
        cove_core::orgs::CreateOrganization {
            owner: Some(UserRef::Name("alice".into())),
            name: "acme".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = server.client();

    // Anonymous visitors are sent to sign in and come back.
    let response = client.get("/repo/new").await;
    response.assert_status(303);
    assert_eq!(response.location(), Some("/user/login?redirect_to=%2Frepo%2Fnew"));

    sign_in(&client, "alice").await;
    let page = client.get_page("/repo/new").await;
    assert_eq!(
        page.texts("select[name=owner] option"),
        ["alice", "acme (organization)"]
    );
    assert_eq!(
        page.attr("select[name=owner] option[selected]", "value")
            .as_deref(),
        Some("alice")
    );
    assert_eq!(
        page.attr("input[name=default_branch]", "value").as_deref(),
        Some("main")
    );
    assert_eq!(
        page.attr("input[name=visibility][checked]", "value").as_deref(),
        Some("private")
    );

    let invalid = submit(
        &client,
        &[
            ("owner", "alice"),
            ("name", "bad name"),
            ("visibility", "public"),
            ("default_branch", "dev"),
        ],
    )
    .await;
    invalid.assert_status(422);
    let page = invalid.page();
    page.assert_exists("#name-error");
    assert_eq!(
        page.attr("input[name=name]", "value").as_deref(),
        Some("bad name")
    );
    assert_eq!(
        page.attr("input[name=visibility][checked]", "value").as_deref(),
        Some("public")
    );
    assert_eq!(
        page.attr("input[name=default_branch]", "value").as_deref(),
        Some("dev")
    );
    submit(&client, &[("owner", "alice"), ("name", "taken")])
        .await
        .assert_status(422)
        .page()
        .assert_exists("#name-error");
    submit(&client, &[("owner", "alice"), ("name", "")])
        .await
        .assert_status(422)
        .page()
        .assert_exists("#name-error");
    submit(&client, &[("owner", "root"), ("name", "sneaky")])
        .await
        .assert_status(422)
        .page()
        .assert_exists("#owner-error, #form-error");

    let created = submit(
        &client,
        &[
            ("owner", "acme"),
            ("name", "fresh"),
            ("description", "Made by hand"),
            ("visibility", "internal"),
            ("default_branch", "trunk"),
        ],
    )
    .await;
    created.assert_status(303);
    assert_eq!(created.location(), Some("/?created=acme%2Ffresh"));
    let repository = repos::get_repository(ctx, &Actor::System, repos::RepoRef::name("acme", "fresh"))
        .await
        .unwrap();
    assert_eq!(repository.description, "Made by hand");
    assert_eq!(repository.visibility, Visibility::Internal);
    assert_eq!(repository.default_branch, "trunk");
    let page = client.get_page(created.location().unwrap()).await;
    page.assert_exists("#created");
    // The dashboard lists the user's own repositories; the organization's is not among them.
    submit(&client, &[("owner", "alice"), ("name", "mine")])
        .await
        .assert_status(303);
    assert!(
        client
            .get_page("/")
            .await
            .texts("#repo-list .list-title")
            .contains(&"alice/mine".to_owned())
    );
}

async fn submit(client: &TestClient, fields: &[(&str, &str)]) -> cove_test::TestResponse {
    client.submit_form("/repo/new", "/repo/new", fields).await
}
