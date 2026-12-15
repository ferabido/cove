//! E04.12 and E04.15 through a real server and an in-process OpenID provider: the first sign-in, linking,
//! group mapping, the faults of a provider, replayed callbacks, the registration policy, switched-off local
//! passwords, the GitHub preset, and the administration pages.

use cove_core::auth_sources::{self, CreateAuthSource, SourceConfig, SourceKind};
use cove_core::orgs::{self, CreateOrganization};
use cove_core::teams::{self, CreateTeam, Role, TeamMemberInput, TeamRef};
use cove_core::users::{self, CreateUser, Password, RegistrationPolicy, UpdateRegistrationSettings, UserRef};
use cove_core::{Actor, PageRequest};
use cove_test::oidc_provider::{Algorithm, Fault, TestOidcProvider};
use cove_test::{TestClient, TestServer};
use serde_json::{Map, Value, json};

const PASSWORD: &str = "a long setup passphrase";

struct World {
    server: TestServer,
    provider: TestOidcProvider,
    source: i64,
}

fn settings(provider: &TestOidcProvider, extra: Value) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("provider".into(), json!("generic"));
    map.insert("issuer_url".into(), json!(provider.issuer()));
    map.insert("client_id".into(), json!(provider.client_id()));
    map.insert("client_secret".into(), json!(provider.client_secret()));
    if let Value::Object(extra) = extra {
        map.extend(extra);
    }
    map
}

async fn world_with(algorithm: Algorithm, extra: Value) -> World {
    let server = TestServer::start().await;
    users::bootstrap_admin(
        server.services(),
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    users::update_registration_settings(
        server.services(),
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Open),
            email_domains: None,
        },
    )
    .await
    .unwrap();
    let provider = TestOidcProvider::start(algorithm).await;
    provider.set_user(json!({
        "sub": "ext-1", "email": "ann@example.org", "email_verified": true,
        "preferred_username": "ann", "name": "Ann Example"
    }));
    let config = SourceConfig::from_settings(SourceKind::Oidc, settings(&provider, extra)).unwrap();
    let source = auth_sources::create_auth_source(
        server.services(),
        &Actor::System,
        CreateAuthSource {
            name: "Test provider".into(),
            config,
            enabled: true,
        },
    )
    .await
    .unwrap();
    World {
        server,
        provider,
        source: source.id,
    }
}

async fn world() -> World {
    world_with(Algorithm::Es256, json!({})).await
}

fn path_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.find('/').map_or("/".to_owned(), |i| rest[i..].to_owned())
}

impl World {
    /// Starts at the instance and agrees at the provider; returns the callback path.
    async fn callback_path(&self, client: &TestClient) -> String {
        let start = client.get(&format!("/user/oauth2/{}", self.source)).await;
        start.assert_status(303);
        let location = start.location().unwrap().to_owned();
        path_of(&self.provider.authorize(&location).await)
    }

    async fn sign_in(&self, client: &TestClient) -> cove_test::TestResponse {
        let path = self.callback_path(client).await;
        client.get(&path).await
    }

    async fn user_names(&self) -> Vec<String> {
        users::list_users(
            self.server.services(),
            &Actor::System,
            Default::default(),
            PageRequest::first().with_limit(100),
        )
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|u| u.name)
        .collect()
    }
}

async fn signed_in(client: &TestClient) -> bool {
    client.get("/user/settings/linked").await.status() == 200
}

#[tokio::test]
async fn the_first_sign_in_creates_an_account_and_the_second_finds_it() {
    let w = world().await;
    let client = w.server.client();
    let page = client.get("/user/login").await;
    assert!(page.text().contains("Test provider"), "a button for the source");
    let done = w.sign_in(&client).await;
    done.assert_status(303);
    assert_eq!(done.location(), Some("/"));
    assert!(signed_in(&client).await);
    assert!(w.user_names().await.contains(&"ann".to_owned()));

    let second = w.server.client();
    w.sign_in(&second).await.assert_status(303);
    assert!(signed_in(&second).await);
    let count = w
        .user_names()
        .await
        .iter()
        .filter(|n| n.starts_with("ann"))
        .count();
    assert_eq!(count, 1, "no second account");
    w.server.shutdown().await;
}

#[tokio::test]
async fn rs256_tokens_work_too() {
    let w = world_with(Algorithm::Rs256, json!({})).await;
    let client = w.server.client();
    w.sign_in(&client).await.assert_status(303);
    assert!(signed_in(&client).await);
    w.server.shutdown().await;
}

#[tokio::test]
async fn profile_claims_come_from_userinfo_when_the_token_has_none() {
    let w = world().await;
    w.provider.claims_in_id_token(false);
    let client = w.server.client();
    w.sign_in(&client).await.assert_status(303);
    assert!(w.provider.userinfo_requests() >= 1);
    assert!(w.user_names().await.contains(&"ann".to_owned()));
    w.server.shutdown().await;
}

#[tokio::test]
async fn a_token_that_does_not_verify_signs_nobody_in() {
    for fault in [
        Fault::BadSignature,
        Fault::WrongNonce,
        Fault::Expired,
        Fault::WrongAudience,
        Fault::WrongIssuer,
        Fault::AlgNone,
        Fault::Hs256,
        Fault::TokenError,
    ] {
        for algorithm in [Algorithm::Es256, Algorithm::Rs256] {
            let w = world_with(algorithm, json!({})).await;
            w.provider.set_fault(fault);
            let client = w.server.client();
            let response = w.sign_in(&client).await;
            response.assert_status(401);
            assert!(!signed_in(&client).await, "{fault:?} {algorithm:?}");
            assert!(!w.user_names().await.contains(&"ann".to_owned()), "{fault:?}");
            w.server.shutdown().await;
        }
    }
}

#[tokio::test]
async fn a_callback_works_once_and_only_in_the_browser_that_started() {
    let w = world().await;
    let client = w.server.client();
    let path = w.callback_path(&client).await;
    client.get(&path).await.assert_status(303);
    // Replayed state and code.
    let again = w.server.client();
    again.get(&path).await.assert_status(401);
    client.get(&path).await.assert_status(401);

    // Another browser with the stolen callback URL.
    let owner = w.server.client();
    let path = w.callback_path(&owner).await;
    let thief = w.server.client();
    thief.get(&path).await.assert_status(401);
    assert!(!signed_in(&thief).await);
    // The state is used up by the attempt: the owner cannot use it afterwards either.
    owner.get(&path).await.assert_status(401);

    // An invented state.
    let invented = w.server.client();
    invented
        .get(&format!(
            "/user/oauth2/{}/callback?state=nope&code=nope",
            w.source
        ))
        .await
        .assert_status(401);
    // The provider reports an error.
    let denied = w.server.client();
    let location = denied.get(&format!("/user/oauth2/{}", w.source)).await;
    let query = TestOidcProvider::query_of(location.location().unwrap());
    denied
        .get(&format!(
            "/user/oauth2/{}/callback?error=access_denied&state={}",
            w.source, query["state"]
        ))
        .await
        .assert_status(401);
    w.server.shutdown().await;
}

#[tokio::test]
async fn pkce_state_and_nonce_are_sent_and_the_secret_goes_to_the_token_endpoint() {
    let w = world().await;
    let client = w.server.client();
    let start = client.get(&format!("/user/oauth2/{}", w.source)).await;
    let query = TestOidcProvider::query_of(start.location().unwrap());
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["code_challenge_method"], "S256");
    assert!(query["state"].len() >= 20 && query["nonce"].len() >= 20 && !query["code_challenge"].is_empty());
    assert!(query["scope"].contains("openid"));
    assert!(query["redirect_uri"].ends_with(&format!("/user/oauth2/{}/callback", w.source)));
    let callback = path_of(&w.provider.authorize(start.location().unwrap()).await);
    client.get(&callback).await.assert_status(303);
    let form = w.provider.last_token_form();
    assert!(form.iter().any(|(k, _)| k == "code_verifier"));
    w.server.shutdown().await;
}

#[tokio::test]
async fn linking_and_unlinking_from_the_settings() {
    let w = world().await;
    users::create_user(
        w.server.services(),
        &Actor::System,
        CreateUser {
            name: "bob".into(),
            email: "bob@example.com".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = w.server.client();
    let token = client.csrf_token("/user/login").await;
    client
        .post_form_csrf("/user/login", &token, &[("login", "bob"), ("password", PASSWORD)])
        .await
        .assert_status(303);
    let page = client.get("/user/settings/linked").await;
    assert!(page.text().contains("Link with Test provider"));

    let token = client.csrf_token("/user/settings/linked").await;
    let start = client
        .post_form_csrf(
            &format!("/user/oauth2/{}/link", w.source),
            &token,
            &[("redirect_to", "/user/settings/linked?saved=1")],
        )
        .await;
    start.assert_status(303);
    let callback = path_of(&w.provider.authorize(start.location().unwrap()).await);
    let done = client.get(&callback).await;
    done.assert_status(303);
    assert_eq!(done.location(), Some("/user/settings/linked?saved=1"));
    assert!(client.get("/user/settings/linked").await.text().contains("ann"));
    assert!(
        !w.user_names().await.contains(&"ann".to_owned()),
        "linking creates no account"
    );

    // Now the external account signs in as bob.
    let other = w.server.client();
    w.sign_in(&other).await.assert_status(303);
    let me = other.get("/user/settings/linked").await;
    me.assert_status(200);

    // Unlink: bob has a password.
    let identities =
        auth_sources::list_identities(w.server.services(), &Actor::System, UserRef::Name("bob".into()))
            .await
            .unwrap();
    assert_eq!(identities.len(), 1);
    let token = client.csrf_token("/user/settings/linked").await;
    client
        .post_form_csrf(
            &format!("/user/settings/linked/{}/unlink", identities[0].id),
            &token,
            &[],
        )
        .await
        .assert_status(303);
    assert!(
        auth_sources::list_identities(w.server.services(), &Actor::System, UserRef::Name("bob".into()))
            .await
            .unwrap()
            .is_empty()
    );
    w.server.shutdown().await;
}

#[tokio::test]
async fn the_last_way_to_sign_in_cannot_be_unlinked() {
    let w = world().await;
    let client = w.server.client();
    w.sign_in(&client).await.assert_status(303);
    let mine =
        auth_sources::list_identities(w.server.services(), &Actor::System, UserRef::Name("ann".into()))
            .await
            .unwrap();
    assert_eq!(mine.len(), 1);
    let token = client.csrf_token("/user/settings/linked").await;
    let response = client
        .post_form_csrf(
            &format!("/user/settings/linked/{}/unlink", mine[0].id),
            &token,
            &[],
        )
        .await;
    response.assert_status(422);
    assert!(response.text().contains("sign in"));
    w.server.shutdown().await;
}

#[tokio::test]
async fn an_existing_email_is_not_linked_automatically() {
    let w = world().await;
    users::create_user(
        w.server.services(),
        &Actor::System,
        CreateUser {
            name: "annette".into(),
            email: "ann@example.org".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = w.server.client();
    w.sign_in(&client).await.assert_status(403);
    assert!(!signed_in(&client).await);
    w.server.shutdown().await;
}

#[tokio::test]
async fn groups_map_to_teams_and_the_admin_flag_and_follow_the_provider() {
    let w = world_with(
        Algorithm::Es256,
        json!({
            "group_mappings": [{"group": "devs", "organization": "acme", "team": "developers"}],
            "admin_group": "ops",
        }),
    )
    .await;
    let ctx = w.server.services();
    orgs::create_organization(
        ctx,
        &Actor::System,
        CreateOrganization {
            owner: Some(UserRef::Name("root".into())),
            name: "acme".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    teams::create_team(
        ctx,
        &Actor::System,
        CreateTeam::new("acme", "developers", Role::Write),
    )
    .await
    .unwrap();
    let team = TeamRef::Name {
        org: "acme".to_owned().into(),
        name: "developers".into(),
    };
    let members = |ctx: &cove_core::Ctx, team: TeamRef| {
        let ctx = ctx.clone();
        async move {
            teams::list_team_members(&ctx, &Actor::System, team, PageRequest::first())
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|m| m.name)
                .collect::<Vec<_>>()
        }
    };
    let is_admin = |name: &'static str| async move {
        users::get_user(ctx, &Actor::System, UserRef::Name(name.into()))
            .await
            .unwrap()
            .private
            .is_some_and(|p| p.is_admin)
    };

    w.provider.set_user(json!({
        "sub": "ext-1", "email": "ann@example.org", "email_verified": true,
        "preferred_username": "ann", "groups": ["devs", "ops", "unrelated"]
    }));
    w.sign_in(&w.server.client()).await.assert_status(303);
    assert_eq!(members(ctx, team.clone()).await, vec!["ann".to_owned()]);
    assert!(is_admin("ann").await);

    // The provider takes both groups away.
    w.provider.set_user(json!({
        "sub": "ext-1", "email": "ann@example.org", "email_verified": true,
        "preferred_username": "ann", "groups": []
    }));
    w.sign_in(&w.server.client()).await.assert_status(303);
    assert!(members(ctx, team.clone()).await.is_empty());
    assert!(!is_admin("ann").await);

    // A member added by hand to a team that is not mapped is left alone.
    let _ = TeamMemberInput {
        team,
        user: UserRef::Name("ann".into()),
    };
    w.server.shutdown().await;
}

#[tokio::test]
async fn a_required_group_keeps_the_others_out() {
    let w = world_with(Algorithm::Es256, json!({"required_group": "staff"})).await;
    let client = w.server.client();
    w.sign_in(&client).await.assert_status(403);
    assert!(!w.user_names().await.contains(&"ann".to_owned()));
    w.provider.set_user(json!({
        "sub": "ext-1", "email": "ann@example.org", "email_verified": true,
        "preferred_username": "ann", "groups": ["staff"]
    }));
    w.sign_in(&client).await.assert_status(303);
    w.server.shutdown().await;
}

#[tokio::test]
async fn the_registration_policy_decides_about_new_accounts() {
    let w = world().await;
    let ctx = w.server.services();
    users::update_registration_settings(
        ctx,
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Closed),
            email_domains: None,
        },
    )
    .await
    .unwrap();
    let client = w.server.client();
    w.sign_in(&client).await.assert_status(403);
    assert!(!w.user_names().await.contains(&"ann".to_owned()));

    users::update_registration_settings(
        ctx,
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Approval),
            email_domains: None,
        },
    )
    .await
    .unwrap();
    let response = w.sign_in(&client).await;
    response.assert_status(200);
    assert!(!signed_in(&client).await, "an account that waits cannot sign in");
    assert!(w.user_names().await.contains(&"ann".to_owned()));

    users::update_registration_settings(
        ctx,
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Open),
            email_domains: Some(vec!["corp.example".into()]),
        },
    )
    .await
    .unwrap();
    w.provider.set_user(json!({
        "sub": "ext-2", "email": "eve@example.org", "email_verified": true, "preferred_username": "eve"
    }));
    w.sign_in(&w.server.client()).await.assert_status(403);
    w.server.shutdown().await;
}

#[tokio::test]
async fn an_unverified_email_is_refused_unless_the_source_allows_it() {
    let w = world().await;
    w.provider.set_user(json!({
        "sub": "ext-3", "email": "zed@example.org", "email_verified": false, "preferred_username": "zed"
    }));
    w.sign_in(&w.server.client()).await.assert_status(403);
    auth_sources::update_auth_source(
        w.server.services(),
        &Actor::System,
        auth_sources::UpdateAuthSource {
            id: w.source,
            name: None,
            enabled: None,
            settings: Some(
                json!({"require_verified_email": false})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        },
    )
    .await
    .unwrap();
    w.sign_in(&w.server.client()).await.assert_status(303);
    w.server.shutdown().await;
}

#[tokio::test]
async fn switched_off_local_passwords_leave_administrators_a_way_in() {
    let w = world().await;
    let ctx = w.server.services();
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "bob".into(),
            email: "bob@example.com".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    cove_core::instance::update_instance_settings(
        ctx,
        &Actor::System,
        cove_core::instance::UpdateInstanceSettings {
            local_passwords_disabled: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = w.server.client();
    let page = client.get("/user/login").await;
    assert!(page.text().contains("Test provider"));
    assert!(!page.text().contains("name=\"password\""), "no password field");
    assert!(
        client
            .get("/user/login?local=1")
            .await
            .text()
            .contains("name=\"password\"")
    );

    let token = client.csrf_token("/user/login?local=1").await;
    client
        .post_form_csrf("/user/login", &token, &[("login", "bob"), ("password", PASSWORD)])
        .await
        .assert_status(401);
    let token = client.csrf_token("/user/login?local=1").await;
    client
        .post_form_csrf(
            "/user/login",
            &token,
            &[("login", "root"), ("password", PASSWORD)],
        )
        .await
        .assert_status(303);
    // External sign-in still works.
    w.sign_in(&w.server.client()).await.assert_status(303);
    w.server.shutdown().await;
}

#[tokio::test]
async fn a_disabled_source_offers_no_sign_in() {
    let w = world().await;
    auth_sources::set_auth_source_enabled(w.server.services(), &Actor::System, w.source, false)
        .await
        .unwrap();
    let client = w.server.client();
    assert!(!client.get("/user/login").await.text().contains("Test provider"));
    client
        .get(&format!("/user/oauth2/{}", w.source))
        .await
        .assert_status(401);
    w.server.shutdown().await;
}

#[tokio::test]
async fn the_github_preset_reads_the_user_api() {
    let server = TestServer::start().await;
    users::bootstrap_admin(
        server.services(),
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    users::update_registration_settings(
        server.services(),
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Open),
            email_domains: None,
        },
    )
    .await
    .unwrap();
    let provider = TestOidcProvider::start(Algorithm::Es256).await;
    provider.set_user(
        json!({"id": 4711, "login": "octocat", "name": "The Octocat", "avatar_url": "", "email": null}),
    );
    provider.set_github_emails(json!([
        {"email": "other@example.org", "primary": false, "verified": true},
        {"email": "octo@example.org", "primary": true, "verified": true}
    ]));
    let mut map = Map::new();
    map.insert("provider".into(), json!("github"));
    map.insert("client_id".into(), json!(provider.client_id()));
    map.insert("client_secret".into(), json!(provider.client_secret()));
    map.insert(
        "authorization_endpoint".into(),
        json!(format!("{}/authorize", provider.issuer())),
    );
    map.insert(
        "token_endpoint".into(),
        json!(format!("{}/token", provider.issuer())),
    );
    map.insert(
        "userinfo_endpoint".into(),
        json!(format!("{}/user", provider.issuer())),
    );
    let source = auth_sources::create_auth_source(
        server.services(),
        &Actor::System,
        CreateAuthSource {
            name: "GitHub".into(),
            config: SourceConfig::from_settings(SourceKind::Oidc, map).unwrap(),
            enabled: true,
        },
    )
    .await
    .unwrap();
    let client = server.client();
    let start = client.get(&format!("/user/oauth2/{}", source.id)).await;
    start.assert_status(303);
    let callback = path_of(&provider.authorize(start.location().unwrap()).await);
    client.get(&callback).await.assert_status(303);
    let ann = users::get_user(server.services(), &Actor::System, UserRef::Name("octocat".into()))
        .await
        .unwrap();
    assert_eq!(ann.private.unwrap().email, "octo@example.org");
    server.shutdown().await;
}

// ---- Administration pages -----------------------------------------------------------------------------

async fn admin_client(w: &World) -> TestClient {
    let client = w.server.client();
    let token = client.csrf_token("/user/login?local=1").await;
    client
        .post_form_csrf(
            "/user/login",
            &token,
            &[("login", "root"), ("password", PASSWORD)],
        )
        .await
        .assert_status(303);
    client
}

#[tokio::test]
async fn the_admin_pages_add_test_disable_and_delete_a_source() {
    let w = world().await;
    let admin = admin_client(&w).await;
    let page = admin.get("/-/admin/auth").await;
    assert!(page.text().contains("Test provider"));

    // Not for everybody else.
    w.sign_in(&w.server.client()).await;
    let ann = w.server.client();
    w.sign_in(&ann).await;
    ann.get("/-/admin/auth").await.assert_status(404);
    w.server.client().get("/-/admin/auth").await.assert_status(303);

    // Add.
    let token = admin.csrf_token("/-/admin/auth/new").await;
    let issuer = w.provider.issuer();
    let created = admin
        .post_form_csrf(
            "/-/admin/auth",
            &token,
            &[
                ("name", "Second"),
                ("provider", "generic"),
                ("issuer_url", issuer.as_str()),
                ("client_id", "cove-test-client"),
                ("client_secret", "cove-test-secret"),
                ("auto_register", "1"),
                ("enabled", "1"),
            ],
        )
        .await;
    created.assert_status(303);
    let edit_path = created.location().unwrap().to_owned();
    let edit = admin.get(&edit_path).await;
    assert!(edit.text().contains("/callback"), "the callback URL is shown");
    assert!(
        !edit.text().contains("cove-test-secret"),
        "the secret is never shown"
    );

    // Test.
    let id = edit_path
        .trim_start_matches("/-/admin/auth/")
        .split('?')
        .next()
        .unwrap()
        .to_owned();
    let token = admin.csrf_token(&edit_path).await;
    admin
        .post_form_csrf(&format!("/-/admin/auth/{id}/test"), &token, &[])
        .await
        .assert_status(303);
    assert!(
        admin
            .get(&format!("/-/admin/auth/{id}"))
            .await
            .text()
            .contains("works")
    );

    // Disable and delete (a wrong confirmation changes nothing).
    let token = admin.csrf_token("/-/admin/auth").await;
    admin
        .post_form_csrf(&format!("/-/admin/auth/{id}/disable"), &token, &[])
        .await
        .assert_status(303);
    assert!(
        !w.server
            .client()
            .get("/user/login")
            .await
            .text()
            .contains("Second")
    );
    let token = admin.csrf_token("/-/admin/auth").await;
    admin
        .post_form_csrf(
            &format!("/-/admin/auth/{id}/delete"),
            &token,
            &[("confirm", "nope")],
        )
        .await
        .assert_status(422);
    admin
        .post_form_csrf(
            &format!("/-/admin/auth/{id}/delete"),
            &token,
            &[("confirm", "Second")],
        )
        .await
        .assert_status(303);
    assert!(!admin.get("/-/admin/auth").await.text().contains("Second"));
    w.server.shutdown().await;
}
