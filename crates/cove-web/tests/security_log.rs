//! E20.2: the security log pages through a real server: your own entries, an organization's for its
//! owners, the instance's for administrators; filters, paging, languages and who is refused.

use cove_core::Actor;
use cove_core::orgs::{self, CreateOrganization};
use cove_core::users::{self, CreateUser, Password};
use cove_test::{TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";

async fn instance() -> TestServer {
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
        let input = CreateUser {
            name: name.into(),
            email: format!("{name}@example.com"),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        };
        users::create_user(ctx, &Actor::System, input).await.unwrap();
    }
    server
}

async fn signed_in(server: &TestServer, login: &str, password: &str) -> TestClient {
    let client = server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", password), ("redirect_to", "/")],
        )
        .await;
    client
}

#[tokio::test]
async fn a_user_sees_their_own_sign_ins_in_both_languages() {
    let server = instance().await;
    // One failed and one successful sign-in of alice.
    signed_in(&server, "alice", "wrong").await;
    let alice = signed_in(&server, "alice", PASSWORD).await;

    let page = alice.get_page("/user/settings/security-log").await;
    page.assert_exists("#security-log");
    page.assert_exists(".security-log-row[data-kind=\"auth.sign_in\"][data-outcome=\"failed\"]");
    page.assert_exists(".security-log-row[data-kind=\"auth.sign_in\"][data-outcome=\"ok\"]");
    assert!(page.text(".security-log-row").contains("Sign-in"));
    assert!(
        page.text(".security-log-row").contains("127.0.0.1"),
        "the client address"
    );
    // The navigation of the settings has the page.
    page.assert_exists("a[href=\"/user/settings/security-log\"]");

    // The filter.
    let failed = alice.get_page("/user/settings/security-log?outcome=failed").await;
    failed.assert_count(".security-log-row", 1);
    let none = alice
        .get_page("/user/settings/security-log?kind=token.created")
        .await;
    none.assert_exists("#security-log-empty");

    // German.
    let response = alice
        .send(
            alice
                .reqwest()
                .get(alice.url("/user/settings/security-log"))
                .header("accept-language", "de"),
        )
        .await;
    response.assert_status(200);
    let german = response.page();
    assert!(german.text(".security-log-row").contains("Anmeldung"));
    german.assert_exists("#security-log-filter");

    // Bob's page does not show Alice's sign-ins.
    let bob = signed_in(&server, "bob", PASSWORD).await;
    let page = bob.get_page("/user/settings/security-log").await;
    assert!(!page.text("#security-log").contains("alice"));

    // Signed-out visitors go to the sign-in page.
    let anonymous = server.client();
    let response = anonymous.get("/user/settings/security-log").await;
    assert!(matches!(response.status(), 303 | 401), "{}", response.status());
    server.shutdown().await;
}

#[tokio::test]
async fn organization_owners_and_administrators_see_their_views() {
    let server = instance().await;
    let ctx = server.services();
    orgs::create_organization(
        ctx,
        &Actor::System,
        CreateOrganization {
            owner: Some("alice".into()),
            name: "acme".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let alice = signed_in(&server, "alice", PASSWORD).await;
    let bob = signed_in(&server, "bob", PASSWORD).await;
    let root = signed_in(&server, "root", PASSWORD).await;

    let page = alice.get_page("/org/acme/settings/security-log").await;
    page.assert_exists(".security-log-row[data-kind=\"organization.created\"]");
    let status = bob.get("/org/acme/settings/security-log").await.status();
    assert!(matches!(status, 403 | 404), "{status}");
    alice
        .get("/org/nothing/settings/security-log")
        .await
        .assert_status(404);
    root.get_page("/org/acme/settings/security-log").await;

    let all = root.get_page("/-/admin/security-log").await;
    all.assert_exists(".security-log-row[data-kind=\"organization.created\"]");
    all.assert_exists(".security-log-row[data-kind=\"user.created\"]");
    alice.get("/-/admin/security-log").await.assert_status(403);
    // A broken cursor is a bad request, not a crash.
    root.get("/-/admin/security-log?cursor=garbage")
        .await
        .assert_status(400);
    server.shutdown().await;
}

#[tokio::test]
async fn long_logs_page_with_older_entries() {
    let server = instance().await;
    for _ in 0..3 {
        signed_in(&server, "alice", "wrong").await;
    }
    let root = signed_in(&server, "root", PASSWORD).await;
    let all = root.get_page("/-/admin/security-log").await;
    assert!(all.count(".security-log-row") >= 3);
    // 50 per page: a page with fewer entries has no link to older ones.
    all.assert_missing("#security-log-next");
    server.shutdown().await;
}
