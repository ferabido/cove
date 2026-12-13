//! E04.5 through a real server: the first-run setup from an empty data directory to the signed-in
//! dashboard, and the styled sign-in pages.

use cove_core::users::{self, CreateUser, Password};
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
async fn first_run_setup_leads_from_an_empty_instance_to_the_signed_in_dashboard() {
    let server = TestServer::start().await;
    let token = server
        .instance()
        .setup_token()
        .expect("a setup token while no administrator exists")
        .to_owned();
    let client = server.client();

    // Every page leads to the setup; the UI's own machinery and the assets stay reachable.
    for path in ["/", "/repo/new"] {
        let response = client.get(path).await;
        response.assert_status(303);
        assert_eq!(response.location(), Some("/-/setup"), "{path}");
    }
    client.get("/-/sample").await.assert_status(200);

    let page = client.get_page("/-/setup").await;
    page.assert_exists("form#setup input[name=token]")
        .assert_exists("form#setup input[name=password][type=password]")
        .assert_exists("form#setup input[name=base_url]");
    assert_eq!(
        page.attr("input[name=base_url]", "value").unwrap(),
        server.base_url()
    );
    let fields = |token: &str, password: &str| {
        vec![
            ("token", token.to_owned()),
            ("name", "root".to_owned()),
            ("email", "root@example.com".to_owned()),
            ("password", password.to_owned()),
            ("password_confirm", password.to_owned()),
            ("instance_name", "Example forge".to_owned()),
            ("base_url", server.base_url()),
        ]
    };
    let post = |fields: Vec<(&'static str, String)>| {
        let client = &client;
        async move {
            let csrf = client.csrf_token("/-/setup").await;
            let refs: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
            client.post_form_csrf("/-/setup", &csrf, &refs).await
        }
    };

    // A wrong token is refused and nothing is created; the typed values come back, the password does not.
    let wrong = post(fields("AAAAA-BBBBB-CCCCC", PASSWORD)).await;
    wrong.assert_status(422);
    let page = wrong.page();
    page.assert_exists("#token-error");
    assert!(!wrong.text().contains(PASSWORD));
    assert_eq!(page.attr("input[name=name]", "value").as_deref(), Some("root"));
    assert!(
        !users::admin_exists(server.services(), &Actor::Anonymous)
            .await
            .unwrap()
    );

    // Mismatched passwords and a bad base URL are field errors too.
    let mut mismatch = fields(&token, PASSWORD);
    mismatch[4].1 = "something else entirely".into();
    post(mismatch)
        .await
        .assert_status(422)
        .page()
        .assert_exists("#password_confirm-error");
    let mut bad_url = fields(&token, PASSWORD);
    bad_url[6].1 = "not a url".into();
    post(bad_url)
        .await
        .assert_status(422)
        .page()
        .assert_exists("#base_url-error");
    assert!(
        !users::admin_exists(server.services(), &Actor::Anonymous)
            .await
            .unwrap()
    );

    // The right token (typed in lower case) creates the administrator and signs them in.
    let done = post(fields(&token.to_lowercase(), PASSWORD)).await;
    done.assert_status(303);
    assert_eq!(done.location(), Some("/"));
    let dashboard = client.get_page("/").await;
    dashboard
        .assert_text(".app-brand-instance", "Example forge")
        .assert_exists("#empty a[href='/repo/new']")
        .assert_exists("#sign-out");
    assert_eq!(server.services().instance_name(), "Example forge");

    // The setup page is gone, for a new visitor too, and the token is useless.
    client.get("/-/setup").await.assert_status(404);
    let stranger = server.client();
    stranger.get("/-/setup").await.assert_status(404);
    let csrf = stranger.csrf_token("/user/login").await;
    stranger
        .post_form_csrf(
            "/-/setup",
            &csrf,
            &[
                ("token", &token),
                ("name", "evil"),
                ("email", "e@example.com"),
                ("password", PASSWORD),
                ("password_confirm", PASSWORD),
            ],
        )
        .await
        .assert_status(404);
    stranger.get("/").await.assert_status(200);
    assert_eq!(
        users::list_users(
            server.services(),
            &Actor::System,
            Default::default(),
            Default::default()
        )
        .await
        .unwrap()
        .items
        .len(),
        1
    );
}

#[tokio::test]
async fn the_sign_in_pages_are_styled_and_keep_their_forms() {
    let server = instance_with_users().await;
    let client = server.client();
    let page = client.get_page("/user/login").await;
    page.assert_exists("link[rel=stylesheet]")
        .assert_exists("form#sign-in input[name=login]")
        .assert_exists("form#sign-in input[name=password]")
        .assert_exists("form#sign-in input[name=_csrf]")
        .assert_exists("form#sign-in button.btn-primary");
    let response = client.get("/user/login").await;
    assert!(
        response
            .header("content-security-policy")
            .unwrap()
            .contains("form-action 'self'")
    );

    let wrong = client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", "alice"), ("password", "nope")],
        )
        .await;
    wrong.assert_status(401);
    wrong
        .page()
        .assert_exists("#sign-in-error")
        .assert_exists("form#sign-in");

    sign_in(&client, "alice").await;
    let page = client.get_page("/user/login").await;
    page.assert_exists("#signed-in").assert_exists("form#sign-out");
    let out = client.submit_form("/", "/user/logout", &[]).await;
    out.assert_status(303);
    client.get_page("/").await.assert_exists("#sign-in-prompt");
}
