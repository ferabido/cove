//! OAuth 2.1 (E03.14, E03.17): applications of each owner type, grants, and the authorization code flow
//! with its attack cases, at the level of the services.

use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use sha2::{Digest, Sha256};

use super::repos::{Fixture, token, user};
use crate::oauth::{
    self, ApplicationOwner, ApplicationQuery, AuthorizeFailure, AuthorizeRequest, ClientCredentials,
    CreateApplication, CreatedApplication, DecisionOutcome, GrantQuery, IssuedTokens, TokenRequest,
    UpdateApplication,
};
use crate::orgs::{self, CreateOrganization};
use crate::repos::Visibility;
use crate::tokens;
use crate::users::{self, UserRef};
use crate::{Actor, ApplicationId, Error, PageRequest, UserId, codes};

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const REDIRECT: &str = "https://client.example/cb";

fn challenge(verifier: &str) -> String {
    Base64UrlUnpadded::encode_string(&Sha256::digest(verifier.as_bytes()))
}

async fn register(f: &Fixture, owner: UserId, name: &str, confidential: bool) -> CreatedApplication {
    oauth::create_application(
        f.ctx(),
        &user(owner, false),
        CreateApplication {
            name: name.to_owned(),
            redirect_uris: vec![REDIRECT.to_owned()],
            confidential,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn request(client_id: &str, scope: &str) -> AuthorizeRequest {
    AuthorizeRequest {
        client_id: client_id.to_owned(),
        redirect_uri: Some(REDIRECT.to_owned()),
        response_type: Some("code".to_owned()),
        scope: Some(scope.to_owned()),
        state: Some("xyz".to_owned()),
        code_challenge: Some(challenge(VERIFIER)),
        code_challenge_method: Some("S256".to_owned()),
        ..Default::default()
    }
}

/// The flow up to the code: authorize, consent, approve.
async fn code_for(f: &Fixture, who: UserId, request: AuthorizeRequest) -> String {
    let actor = user(who, false);
    let id = oauth::begin_authorization(f.ctx(), &actor, request)
        .await
        .unwrap();
    match oauth::decide_authorization(f.ctx(), &actor, &id, true)
        .await
        .unwrap()
        .outcome
    {
        DecisionOutcome::Approved(code) => code.expose().to_owned(),
        DecisionOutcome::Denied => panic!("approved"),
    }
}

fn exchange(app: &CreatedApplication, code: &str, verifier: &str) -> TokenRequest {
    TokenRequest {
        client: ClientCredentials {
            client_id: Some(app.application.client_id.clone()),
            client_secret: app.secret.as_ref().map(|s| s.expose().to_owned()),
        },
        grant_type: "authorization_code".to_owned(),
        code: Some(code.to_owned()),
        redirect_uri: Some(REDIRECT.to_owned()),
        code_verifier: Some(verifier.to_owned()),
        ..Default::default()
    }
}

fn refresh_request(app: &CreatedApplication, refresh: &str, scope: Option<&str>) -> TokenRequest {
    TokenRequest {
        client: exchange(app, "", "").client,
        grant_type: "refresh_token".to_owned(),
        refresh_token: Some(refresh.to_owned()),
        scope: scope.map(str::to_owned),
        ..Default::default()
    }
}

async fn full_flow(f: &Fixture, who: UserId, app: &CreatedApplication, scope: &str) -> IssuedTokens {
    let code = code_for(f, who, request(&app.application.client_id, scope)).await;
    oauth::issue_tokens(f.ctx(), exchange(app, &code, VERIFIER))
        .await
        .unwrap()
}

async fn works(f: &Fixture, issued: &IssuedTokens) -> bool {
    tokens::authenticate_token(f.ctx(), issued.access_token.expose())
        .await
        .is_ok()
}

fn failure_code(result: Result<String, AuthorizeFailure>) -> String {
    match result.unwrap_err() {
        AuthorizeFailure::Invalid(error) => format!("direct:{}", error.code),
        AuthorizeFailure::Redirect { error, .. } => format!("redirect:{}", error.code),
    }
}

#[tokio::test]
async fn the_code_flow_issues_an_ordinary_token_with_the_granted_scopes() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let issued = full_flow(&f, f.alice, &app, "read:repository write:issue").await;

    assert_eq!(issued.scope(), "write:issue read:repository");
    assert_eq!(issued.expires_in, 3600);
    let actor = tokens::authenticate_token(f.ctx(), issued.access_token.expose())
        .await
        .unwrap();
    let Actor::Token(actor) = actor else {
        panic!("a token actor")
    };
    assert_eq!(actor.user(), f.alice);
    assert_eq!(actor.scopes().to_string(), "write:issue,read:repository");
    assert!(!actor.read_only());
    // An hour later the access token is over; the refresh token makes a new one.
    f.t.clock.advance(Duration::from_secs(3601));
    assert!(!works(&f, &issued).await);
    let again = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&app, issued.refresh_token.expose(), None),
    )
    .await
    .unwrap();
    assert!(works(&f, &again).await);
    // The tokens of a grant are not in the list of the user's own tokens.
    let own = tokens::list_tokens(
        f.ctx(),
        &user(f.alice, false),
        Default::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert!(own.items.is_empty());
}

#[tokio::test]
async fn pkce_is_required_and_the_wrong_verifier_burns_the_code() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let id = &app.application.client_id;
    let actor = user(f.alice, false);

    let mut no_challenge = request(id, "read:user");
    no_challenge.code_challenge = None;
    no_challenge.code_challenge_method = None;
    assert_eq!(
        failure_code(oauth::begin_authorization(f.ctx(), &actor, no_challenge).await),
        "redirect:invalid_request"
    );
    let mut plain = request(id, "read:user");
    plain.code_challenge_method = Some("plain".to_owned());
    assert_eq!(
        failure_code(oauth::begin_authorization(f.ctx(), &actor, plain).await),
        "redirect:invalid_request"
    );
    let mut no_method = request(id, "read:user");
    no_method.code_challenge_method = None;
    assert_eq!(
        failure_code(oauth::begin_authorization(f.ctx(), &actor, no_method).await),
        "redirect:invalid_request"
    );

    let code = code_for(&f, f.alice, request(id, "read:user")).await;
    let wrong = oauth::issue_tokens(f.ctx(), exchange(&app, &code, &"a".repeat(43))).await;
    assert_eq!(wrong.unwrap_err().code, "invalid_grant");
    // The code is gone: even the right verifier does not work now.
    let right = oauth::issue_tokens(f.ctx(), exchange(&app, &code, VERIFIER)).await;
    assert_eq!(right.unwrap_err().code, "invalid_grant");
    // No verifier at all is a malformed request.
    let code = code_for(&f, f.alice, request(id, "read:user")).await;
    let mut missing = exchange(&app, &code, VERIFIER);
    missing.code_verifier = None;
    assert_eq!(
        oauth::issue_tokens(f.ctx(), missing).await.unwrap_err().code,
        "invalid_request"
    );
}

#[tokio::test]
async fn reusing_a_code_revokes_the_tokens_made_from_it() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let code = code_for(&f, f.alice, request(&app.application.client_id, "read:user")).await;
    let issued = oauth::issue_tokens(f.ctx(), exchange(&app, &code, VERIFIER))
        .await
        .unwrap();
    assert!(works(&f, &issued).await);

    let replay = oauth::issue_tokens(f.ctx(), exchange(&app, &code, VERIFIER)).await;
    assert_eq!(replay.unwrap_err().code, "invalid_grant");
    assert!(!works(&f, &issued).await, "the access token is revoked");
    let refresh = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&app, issued.refresh_token.expose(), None),
    )
    .await;
    assert_eq!(
        refresh.unwrap_err().code,
        "invalid_grant",
        "and the refresh token"
    );
    let grants = oauth::list_grants(
        f.ctx(),
        &user(f.alice, false),
        GrantQuery::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert!(grants.items.is_empty());
}

#[tokio::test]
async fn redirect_uris_match_exactly_and_unknown_ones_are_never_redirected_to() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let id = &app.application.client_id;
    let actor = user(f.alice, false);
    for bad in [
        "https://evil.example/cb",
        "https://client.example/cb/",
        "https://client.example/cb?x=1",
        "https://client.example.evil.test/cb",
        "http://client.example/cb",
    ] {
        let mut r = request(id, "read:user");
        r.redirect_uri = Some(bad.to_owned());
        assert_eq!(
            failure_code(oauth::begin_authorization(f.ctx(), &actor, r).await),
            "direct:invalid_request",
            "{bad}"
        );
    }
    assert_eq!(
        failure_code(
            oauth::begin_authorization(f.ctx(), &actor, request("cove_app_unknown", "read:user")).await
        ),
        "direct:invalid_client"
    );
    // Other errors go to the registered URI, with the state.
    let mut r = request(id, "read:user");
    r.response_type = Some("token".to_owned());
    match oauth::begin_authorization(f.ctx(), &actor, r).await.unwrap_err() {
        AuthorizeFailure::Redirect {
            redirect_uri,
            error,
            state,
        } => {
            assert_eq!(
                (redirect_uri.as_str(), error.code, state.as_deref()),
                (REDIRECT, "unsupported_response_type", Some("xyz"))
            );
        }
        other => panic!("{other:?}"),
    }
    // The token request must repeat the redirect URI of the authorization request.
    let code = code_for(&f, f.alice, request(id, "read:user")).await;
    let mut other = exchange(&app, &code, VERIFIER);
    other.redirect_uri = Some("https://client.example/other".to_owned());
    assert_eq!(
        oauth::issue_tokens(f.ctx(), other).await.unwrap_err().code,
        "invalid_grant"
    );
    let code = code_for(&f, f.alice, request(id, "read:user")).await;
    let mut omitted = exchange(&app, &code, VERIFIER);
    omitted.redirect_uri = None;
    assert_eq!(
        oauth::issue_tokens(f.ctx(), omitted).await.unwrap_err().code,
        "invalid_grant"
    );
}

#[tokio::test]
async fn a_loopback_client_may_choose_its_port() {
    let f = Fixture::new().await;
    let app = oauth::create_application(
        f.ctx(),
        &user(f.alice, false),
        CreateApplication {
            name: "CLI".to_owned(),
            redirect_uris: vec!["http://127.0.0.1/callback".to_owned()],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut r = request(&app.application.client_id, "read:user");
    r.redirect_uri = Some("http://127.0.0.1:49152/callback".to_owned());
    assert!(
        oauth::begin_authorization(f.ctx(), &user(f.alice, false), r)
            .await
            .is_ok()
    );
    // A request without a redirect_uri uses the only registered one.
    let mut r = request(&app.application.client_id, "read:user");
    r.redirect_uri = None;
    assert!(
        oauth::begin_authorization(f.ctx(), &user(f.alice, false), r)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn refresh_tokens_rotate_and_a_reused_one_revokes_the_grant() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let first = full_flow(&f, f.alice, &app, "read:repository").await;
    let second = oauth::issue_tokens(f.ctx(), refresh_request(&app, first.refresh_token.expose(), None))
        .await
        .unwrap();
    assert_ne!(first.refresh_token.expose(), second.refresh_token.expose());
    assert!(works(&f, &second).await);

    // The first refresh token again: it leaked. Everything of the grant goes.
    let replay =
        oauth::issue_tokens(f.ctx(), refresh_request(&app, first.refresh_token.expose(), None)).await;
    assert_eq!(replay.unwrap_err().code, "invalid_grant");
    assert!(!works(&f, &first).await);
    assert!(!works(&f, &second).await);
    let current = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&app, second.refresh_token.expose(), None),
    )
    .await;
    assert_eq!(current.unwrap_err().code, "invalid_grant");
}

#[tokio::test]
async fn a_refresh_may_narrow_the_scopes_but_never_widen_them() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let first = full_flow(&f, f.alice, &app, "write:repository read:issue").await;
    let wider = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&app, first.refresh_token.expose(), Some("write:issue")),
    )
    .await;
    assert_eq!(wider.unwrap_err().code, "invalid_scope");
    // The refused request did not use the token up.
    let narrow = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&app, first.refresh_token.expose(), Some("read:repository")),
    )
    .await
    .unwrap();
    assert_eq!(narrow.scope(), "read:repository");
    let Actor::Token(actor) = tokens::authenticate_token(f.ctx(), narrow.access_token.expose())
        .await
        .unwrap()
    else {
        panic!("a token actor")
    };
    assert_eq!(actor.scopes().to_string(), "read:repository");
    // The grant itself is unchanged: a later refresh without scope has the granted ones again.
    let back = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&app, narrow.refresh_token.expose(), None),
    )
    .await
    .unwrap();
    assert_eq!(back.scope(), "read:issue write:repository");
}

#[tokio::test]
async fn an_expired_code_and_a_foreign_client_get_nothing() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let other = register(&f, f.alice, "Other", false).await;
    let code = code_for(&f, f.alice, request(&app.application.client_id, "read:user")).await;
    f.t.clock.advance(Duration::from_secs(61));
    let late = oauth::issue_tokens(f.ctx(), exchange(&app, &code, VERIFIER)).await;
    assert_eq!(late.unwrap_err().code, "invalid_grant");

    let code = code_for(&f, f.alice, request(&app.application.client_id, "read:user")).await;
    let stolen = oauth::issue_tokens(f.ctx(), exchange(&other, &code, VERIFIER)).await;
    assert_eq!(stolen.unwrap_err().code, "invalid_grant");
    let owner = oauth::issue_tokens(f.ctx(), exchange(&app, &code, VERIFIER)).await;
    assert_eq!(owner.unwrap_err().code, "invalid_grant", "burnt");

    // A refresh token of one client does not work for another.
    let issued = full_flow(&f, f.alice, &app, "read:user").await;
    let foreign = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&other, issued.refresh_token.expose(), None),
    )
    .await;
    assert_eq!(foreign.unwrap_err().code, "invalid_grant");
    assert!(works(&f, &issued).await, "only a rotated token is a leak");
}

#[tokio::test]
async fn confidential_clients_authenticate_with_their_secret() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Server", true).await;
    let secret = app.secret.as_ref().unwrap().expose().to_owned();
    assert!(secret.starts_with("cove_cs_"));
    let code = code_for(&f, f.alice, request(&app.application.client_id, "read:user")).await;

    let mut none = exchange(&app, &code, VERIFIER);
    none.client.client_secret = None;
    assert_eq!(
        oauth::issue_tokens(f.ctx(), none).await.unwrap_err().code,
        "invalid_client"
    );
    let mut wrong = exchange(&app, &code, VERIFIER);
    let last = if secret.ends_with('x') { 'y' } else { 'x' };
    wrong.client.client_secret = Some(format!("{}{last}", &secret[..secret.len() - 1]));
    assert_eq!(
        oauth::issue_tokens(f.ctx(), wrong).await.unwrap_err().code,
        "invalid_client"
    );
    // A failed authentication did not use the code up.
    assert!(
        oauth::issue_tokens(f.ctx(), exchange(&app, &code, VERIFIER))
            .await
            .is_ok()
    );

    // A public client does not present a secret.
    let public = register(&f, f.alice, "Public", false).await;
    let code = code_for(&f, f.alice, request(&public.application.client_id, "read:user")).await;
    let mut with_secret = exchange(&public, &code, VERIFIER);
    with_secret.client.client_secret = Some(secret.clone());
    assert_eq!(
        oauth::issue_tokens(f.ctx(), with_secret).await.unwrap_err().code,
        "invalid_client"
    );
    assert!(
        oauth::issue_tokens(f.ctx(), exchange(&public, &code, VERIFIER))
            .await
            .is_ok()
    );

    // Rotating the secret ends the old one.
    let rotated = oauth::rotate_application_secret(f.ctx(), &user(f.alice, false), app.application.id)
        .await
        .unwrap();
    assert_ne!(rotated.secret.as_ref().unwrap().expose(), secret);
    let code = code_for(&f, f.alice, request(&app.application.client_id, "read:user")).await;
    assert_eq!(
        oauth::issue_tokens(f.ctx(), exchange(&app, &code, VERIFIER))
            .await
            .unwrap_err()
            .code,
        "invalid_client"
    );
    assert!(
        oauth::issue_tokens(f.ctx(), exchange(&rotated, &code, VERIFIER))
            .await
            .is_ok()
    );
    // A public client has no secret to rotate.
    assert_eq!(
        oauth::rotate_application_secret(f.ctx(), &user(f.alice, false), public.application.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn consent_belongs_to_the_user_who_asked_and_is_used_up_by_the_decision() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let id = oauth::begin_authorization(f.ctx(), &alice, request(&app.application.client_id, "read:user"))
        .await
        .unwrap();
    let pending = oauth::pending_authorization(f.ctx(), &alice, &id).await.unwrap();
    assert_eq!(pending.application_name, "Agent");
    assert_eq!(pending.redirect_host, "client.example");
    assert_eq!(pending.scopes.to_string(), "read:user");
    assert_eq!(pending.repositories, None);
    // Bob cannot see or decide Alice's request.
    assert_eq!(
        oauth::pending_authorization(f.ctx(), &bob, &id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        oauth::decide_authorization(f.ctx(), &bob, &id, true)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        oauth::pending_authorization(f.ctx(), &Actor::Anonymous, &id)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    let denied = oauth::decide_authorization(f.ctx(), &alice, &id, false)
        .await
        .unwrap();
    assert_eq!(
        (denied.outcome, denied.state.as_deref()),
        (DecisionOutcome::Denied, Some("xyz"))
    );
    assert_eq!(
        oauth::decide_authorization(f.ctx(), &alice, &id, true)
            .await
            .unwrap_err(),
        Error::NotFound
    );

    // A request that waited too long is gone.
    let id = oauth::begin_authorization(f.ctx(), &alice, request(&app.application.client_id, "read:user"))
        .await
        .unwrap();
    f.t.clock.advance(Duration::from_secs(601));
    assert_eq!(
        oauth::decide_authorization(f.ctx(), &alice, &id, true)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    // Only a user in a session starts a flow.
    let token_actor = token(f.alice, false, "all", None, false);
    assert!(matches!(
        oauth::begin_authorization(
            f.ctx(),
            &token_actor,
            request(&app.application.client_id, "read:user")
        )
        .await,
        Err(AuthorizeFailure::Invalid(_))
    ));
}

#[tokio::test]
async fn scopes_and_resources_are_checked() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let id = &app.application.client_id;
    let alice = user(f.alice, false);
    for scope in ["", "read:nothing", "read:user,write:issue"] {
        assert_eq!(
            failure_code(oauth::begin_authorization(f.ctx(), &alice, request(id, scope)).await),
            "redirect:invalid_scope",
            "{scope:?}"
        );
    }
    let mut none = request(id, "read:user");
    none.scope = None;
    assert_eq!(
        failure_code(oauth::begin_authorization(f.ctx(), &alice, none).await),
        "redirect:invalid_scope"
    );
    // Administration scopes only for administrators.
    assert_eq!(
        failure_code(oauth::begin_authorization(f.ctx(), &alice, request(id, "write:admin")).await),
        "redirect:invalid_scope"
    );
    assert_eq!(
        failure_code(oauth::begin_authorization(f.ctx(), &alice, request(id, "all")).await),
        "redirect:invalid_scope"
    );
    assert!(
        oauth::begin_authorization(f.ctx(), &user(f.admin, true), request(id, "write:admin"))
            .await
            .is_ok()
    );
    // Resource indicators: this server only.
    let mut other = request(id, "read:user");
    other.resource = Some("https://other.example/mcp".to_owned());
    assert_eq!(
        failure_code(oauth::begin_authorization(f.ctx(), &alice, other).await),
        "redirect:invalid_target"
    );
    let mut mine = request(id, "read:user");
    mine.resource = Some(format!("{}/mcp", f.ctx().base_url()));
    assert!(oauth::begin_authorization(f.ctx(), &alice, mine).await.is_ok());
    let code = code_for(&f, f.alice, request(id, "read:user")).await;
    let mut wrong = exchange(&app, &code, VERIFIER);
    wrong.resource = Some("https://other.example/".to_owned());
    assert_eq!(
        oauth::issue_tokens(f.ctx(), wrong).await.unwrap_err().code,
        "invalid_target"
    );
    let mut unknown = exchange(&app, &code, VERIFIER);
    unknown.grant_type = "password".to_owned();
    assert_eq!(
        oauth::issue_tokens(f.ctx(), unknown).await.unwrap_err().code,
        "unsupported_grant_type"
    );
}

#[tokio::test]
async fn a_grant_can_be_restricted_to_repositories() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let one = f.create(f.alice, "one", Visibility::Private).await;
    let two = f.create(f.alice, "two", Visibility::Private).await;
    let mut r = request(&app.application.client_id, "read:repository");
    r.repositories = vec!["alice/one".to_owned()];
    let alice = user(f.alice, false);
    let id = oauth::begin_authorization(f.ctx(), &alice, r.clone())
        .await
        .unwrap();
    let pending = oauth::pending_authorization(f.ctx(), &alice, &id).await.unwrap();
    assert_eq!(pending.repositories, Some(vec!["alice/one".to_owned()]));
    let code = code_for(&f, f.alice, r).await;
    let issued = oauth::issue_tokens(f.ctx(), exchange(&app, &code, VERIFIER))
        .await
        .unwrap();
    let Actor::Token(actor) = tokens::authenticate_token(f.ctx(), issued.access_token.expose())
        .await
        .unwrap()
    else {
        panic!("a token actor")
    };
    assert_eq!(actor.repositories(), Some([one.id].as_slice()));
    assert!(!actor.repositories().unwrap().contains(&two.id));
    // A repository the user cannot see is refused (and not told apart from one that does not exist).
    let mut bobs = request(&app.application.client_id, "read:repository");
    bobs.repositories = vec!["alice/one".to_owned()];
    assert_eq!(
        failure_code(oauth::begin_authorization(f.ctx(), &user(f.bob, false), bobs).await),
        "redirect:invalid_request"
    );
    let grants = oauth::list_grants(f.ctx(), &alice, GrantQuery::default(), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(grants.items[0].repositories, Some(vec![one.id]));
}

#[tokio::test]
async fn a_revoked_grant_invalidates_its_tokens_at_once() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let issued = full_flow(&f, f.alice, &app, "read:user").await;
    let other = full_flow(&f, f.alice, &app, "read:user").await;
    let alice = user(f.alice, false);
    let grants = oauth::list_grants(f.ctx(), &alice, GrantQuery::default(), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(grants.items.len(), 2);
    let grant = &grants.items[0];
    assert_eq!(
        (grant.application.name.as_str(), grant.scopes.to_string().as_str()),
        ("Agent", "read:user")
    );

    // Others cannot see or revoke it.
    assert_eq!(
        oauth::get_grant(f.ctx(), &user(f.bob, false), grant.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        oauth::revoke_grant(f.ctx(), &user(f.bob, false), grant.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert!(works(&f, &issued).await);
    // A read-only token cannot revoke.
    assert_eq!(
        oauth::revoke_grant(
            f.ctx(),
            &token(f.alice, false, "read:user", None, false),
            grant.id
        )
        .await
        .unwrap_err(),
        Error::Forbidden
    );

    oauth::revoke_grant(f.ctx(), &alice, grant.id).await.unwrap();
    assert!(!works(&f, &issued).await);
    assert!(works(&f, &other).await, "another grant is untouched");
    let refresh = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&app, issued.refresh_token.expose(), None),
    )
    .await;
    assert_eq!(refresh.unwrap_err().code, "invalid_grant");
    assert_eq!(
        oauth::revoke_grant(f.ctx(), &alice, grant.id).await.unwrap_err(),
        Error::NotFound
    );
    // An administrator may revoke anyone's.
    let second = oauth::list_grants(f.ctx(), &alice, GrantQuery::default(), PageRequest::first())
        .await
        .unwrap()
        .items[0]
        .id;
    oauth::revoke_grant(f.ctx(), &user(f.admin, true), second)
        .await
        .unwrap();
    assert!(!works(&f, &other).await);
    // Deleting the application removes grants too.
    let third = full_flow(&f, f.alice, &app, "read:user").await;
    oauth::delete_application(f.ctx(), &alice, app.application.id)
        .await
        .unwrap();
    assert!(!works(&f, &third).await);
}

#[tokio::test]
async fn a_disabled_user_gets_no_tokens() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let issued = full_flow(&f, f.alice, &app, "read:user").await;
    let code = code_for(&f, f.alice, request(&app.application.client_id, "read:user")).await;
    users::disable_user(f.ctx(), &Actor::System, UserRef::Id(f.alice))
        .await
        .unwrap();
    assert!(!works(&f, &issued).await);
    assert_eq!(
        oauth::issue_tokens(f.ctx(), exchange(&app, &code, VERIFIER))
            .await
            .unwrap_err()
            .code,
        "invalid_grant"
    );
    assert_eq!(
        oauth::issue_tokens(
            f.ctx(),
            refresh_request(&app, issued.refresh_token.expose(), None)
        )
        .await
        .unwrap_err()
        .code,
        "invalid_grant"
    );
}

#[tokio::test]
async fn revocation_by_the_client_ends_the_grant_and_reveals_nothing() {
    let f = Fixture::new().await;
    let app = register(&f, f.alice, "Agent", false).await;
    let other = register(&f, f.alice, "Other", false).await;
    let issued = full_flow(&f, f.alice, &app, "read:user").await;
    let client = |a: &CreatedApplication| exchange(a, "", "").client;
    // Another client's request, and nonsense, change nothing and succeed.
    oauth::revoke(f.ctx(), client(&other), issued.access_token.expose())
        .await
        .unwrap();
    oauth::revoke(f.ctx(), client(&other), issued.refresh_token.expose())
        .await
        .unwrap();
    oauth::revoke(f.ctx(), client(&app), "nonsense").await.unwrap();
    assert!(works(&f, &issued).await);
    assert_eq!(
        oauth::revoke(
            f.ctx(),
            ClientCredentials::default(),
            issued.access_token.expose()
        )
        .await
        .unwrap_err()
        .code,
        "invalid_client"
    );
    oauth::revoke(f.ctx(), client(&app), issued.access_token.expose())
        .await
        .unwrap();
    assert!(!works(&f, &issued).await);
    let refresh = oauth::issue_tokens(
        f.ctx(),
        refresh_request(&app, issued.refresh_token.expose(), None),
    )
    .await;
    assert_eq!(refresh.unwrap_err().code, "invalid_grant");
    let again = full_flow(&f, f.alice, &app, "read:user").await;
    oauth::revoke(f.ctx(), client(&app), again.refresh_token.expose())
        .await
        .unwrap();
    assert!(!works(&f, &again).await);
}

// ---- Applications of each owner type ----

async fn make_org(f: &Fixture, owner: UserId, name: &str) -> UserId {
    orgs::create_organization(
        f.ctx(),
        &user(owner, false),
        CreateOrganization {
            name: name.to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id
}

fn app_input(owner: Option<ApplicationOwner>, name: &str) -> CreateApplication {
    CreateApplication {
        owner,
        name: name.to_owned(),
        redirect_uris: vec![REDIRECT.to_owned()],
        confidential: true,
    }
}

async fn names(f: &Fixture, actor: &Actor, owner: Option<ApplicationOwner>) -> Result<Vec<String>, Error> {
    let page =
        oauth::list_applications(f.ctx(), actor, ApplicationQuery { owner }, PageRequest::first()).await?;
    Ok(page.items.into_iter().map(|a| a.name).collect())
}

#[tokio::test]
async fn applications_of_a_user() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let created = oauth::create_application(f.ctx(), &alice, app_input(None, "Mine"))
        .await
        .unwrap();
    let info = &created.application;
    assert_eq!(
        (
            info.owner.id,
            info.confidential,
            info.client_id.starts_with("cove_app_")
        ),
        (Some(f.alice), true, true)
    );
    // The secret is stored hashed only: nothing in a listing carries it.
    assert!(
        !format!(
            "{:?}",
            oauth::get_application(f.ctx(), &alice, info.id).await.unwrap()
        )
        .contains(created.secret.as_ref().unwrap().expose())
    );
    assert_eq!(names(&f, &alice, None).await.unwrap(), ["Mine"]);

    assert_eq!(
        oauth::create_application(f.ctx(), &alice, app_input(None, "mine"))
            .await
            .unwrap_err(),
        Error::conflict(codes::NAME_TAKEN)
    );
    for (input, field, code) in [
        (app_input(None, " "), "name", codes::REQUIRED),
        (app_input(None, &"x".repeat(101)), "name", codes::TOO_LONG),
        (
            CreateApplication {
                redirect_uris: vec![],
                ..app_input(None, "a")
            },
            "redirect_uris",
            codes::REQUIRED,
        ),
        (
            CreateApplication {
                redirect_uris: vec!["http://evil.example/cb".into()],
                ..app_input(None, "a")
            },
            "redirect_uris",
            codes::NOT_ALLOWED,
        ),
        (
            CreateApplication {
                redirect_uris: vec!["https://a.example/cb#x".into()],
                ..app_input(None, "a")
            },
            "redirect_uris",
            codes::INVALID,
        ),
        (
            CreateApplication {
                redirect_uris: vec!["javascript:alert(1)".into()],
                ..app_input(None, "a")
            },
            "redirect_uris",
            codes::NOT_ALLOWED,
        ),
    ] {
        assert_eq!(
            oauth::create_application(f.ctx(), &alice, input)
                .await
                .unwrap_err(),
            Error::invalid(field, code)
        );
    }

    // Bob cannot see, change or delete it, nor list Alice's.
    let bob = user(f.bob, false);
    assert_eq!(
        oauth::get_application(f.ctx(), &bob, info.id).await.unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        oauth::delete_application(f.ctx(), &bob, info.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        names(&f, &bob, Some(ApplicationOwner::User(UserRef::Id(f.alice))))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        oauth::create_application(
            f.ctx(),
            &bob,
            app_input(Some(ApplicationOwner::User(UserRef::Id(f.alice))), "x")
        )
        .await
        .unwrap_err(),
        Error::NotFound
    );
    // An administrator can.
    let admin = user(f.admin, true);
    assert_eq!(
        names(
            &f,
            &admin,
            Some(ApplicationOwner::User(UserRef::Name("alice".into())))
        )
        .await
        .unwrap(),
        ["Mine"]
    );

    // Update: rename, new redirect URIs.
    let updated = oauth::update_application(
        f.ctx(),
        &alice,
        UpdateApplication {
            application: info.id,
            name: Some("Renamed".into()),
            redirect_uris: Some(vec![
                "https://a.example/cb".into(),
                "https://a.example/cb".into(),
                "https://b.example/cb".into(),
            ]),
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.name, "Renamed");
    assert_eq!(
        updated.redirect_uris,
        ["https://a.example/cb", "https://b.example/cb"]
    );
    assert_eq!(
        oauth::get_application(f.ctx(), &alice, info.id).await.unwrap(),
        updated
    );

    // Tokens: scope and read-only flag.
    let reader = token(f.alice, false, "read:user", None, false);
    assert_eq!(names(&f, &reader, None).await.unwrap(), ["Renamed"]);
    assert_eq!(
        oauth::delete_application(f.ctx(), &reader, info.id)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        names(&f, &token(f.alice, false, "read:issue", None, false), None)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        names(&f, &Actor::Anonymous, None).await.unwrap_err(),
        Error::Unauthenticated
    );

    oauth::delete_application(f.ctx(), &alice, info.id).await.unwrap();
    assert_eq!(
        oauth::get_application(f.ctx(), &alice, info.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn applications_of_an_organization_belong_to_its_owners() {
    let f = Fixture::new().await;
    let acme = make_org(&f, f.alice, "acme").await;
    let owner = Some(ApplicationOwner::Organization(acme.into()));
    let alice = user(f.alice, false);
    let created = oauth::create_application(f.ctx(), &alice, app_input(owner.clone(), "Acme bot"))
        .await
        .unwrap();
    assert_eq!(created.application.owner.id, Some(acme));
    assert_eq!(names(&f, &alice, owner.clone()).await.unwrap(), ["Acme bot"]);
    // By name too; not in the user's own list.
    assert_eq!(
        names(&f, &alice, Some(ApplicationOwner::Organization("acme".into())))
            .await
            .unwrap(),
        ["Acme bot"]
    );
    assert!(names(&f, &alice, None).await.unwrap().is_empty());

    // A non-member sees nothing and changes nothing.
    let bob = user(f.bob, false);
    assert_eq!(names(&f, &bob, owner.clone()).await.unwrap_err(), Error::NotFound);
    assert_eq!(
        oauth::get_application(f.ctx(), &bob, created.application.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        oauth::create_application(f.ctx(), &bob, app_input(owner.clone(), "Evil"))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    // A token needs the organization scope; an administrator manages any organization's.
    assert_eq!(
        oauth::delete_application(
            f.ctx(),
            &token(f.alice, false, "write:user", None, false),
            created.application.id
        )
        .await
        .unwrap_err(),
        Error::Forbidden
    );
    let admin = user(f.admin, true);
    assert_eq!(names(&f, &admin, owner.clone()).await.unwrap(), ["Acme bot"]);
    oauth::delete_application(
        f.ctx(),
        &token(f.alice, false, "write:organization", None, false),
        created.application.id,
    )
    .await
    .unwrap();
    assert!(names(&f, &alice, owner).await.unwrap().is_empty());
}

#[tokio::test]
async fn applications_of_the_instance_belong_to_administrators() {
    let f = Fixture::new().await;
    let admin = user(f.admin, true);
    let owner = Some(ApplicationOwner::Instance);
    let created = oauth::create_application(f.ctx(), &admin, app_input(owner.clone(), "Forge CLI"))
        .await
        .unwrap();
    assert_eq!(created.application.owner.id, None);
    assert_eq!(names(&f, &admin, owner.clone()).await.unwrap(), ["Forge CLI"]);
    assert_eq!(
        oauth::create_application(f.ctx(), &admin, app_input(owner.clone(), "forge cli"))
            .await
            .unwrap_err(),
        Error::conflict(codes::NAME_TAKEN)
    );

    let alice = user(f.alice, false);
    assert_eq!(
        names(&f, &alice, owner.clone()).await.unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        oauth::create_application(f.ctx(), &alice, app_input(owner.clone(), "x"))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        oauth::get_application(f.ctx(), &alice, created.application.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        oauth::delete_application(f.ctx(), &alice, created.application.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    // A token of the administrator needs the admin scope.
    assert_eq!(
        names(&f, &token(f.admin, true, "read:user", None, false), owner.clone())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        names(
            &f,
            &token(f.admin, true, "read:admin", None, false),
            owner.clone()
        )
        .await
        .unwrap(),
        ["Forge CLI"]
    );
    // Any user may authorize an instance application.
    let id = oauth::begin_authorization(
        f.ctx(),
        &alice,
        AuthorizeRequest {
            redirect_uri: Some(REDIRECT.to_owned()),
            ..request(&created.application.client_id, "read:user")
        },
    )
    .await;
    assert!(id.is_ok());
    // System names the owner; without one it has none.
    assert_eq!(
        oauth::create_application(f.ctx(), &Actor::System, app_input(None, "x"))
            .await
            .unwrap_err(),
        Error::invalid("owner", codes::REQUIRED)
    );
    assert!(
        oauth::create_application(f.ctx(), &Actor::System, app_input(owner, "System made"))
            .await
            .is_ok()
    );
    let _: ApplicationId = created.application.id;
}

#[tokio::test]
async fn listings_are_paged() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    for n in 0..5 {
        register(&f, f.alice, &format!("app{n}"), false).await;
    }
    let first = oauth::list_applications(
        f.ctx(),
        &alice,
        ApplicationQuery::default(),
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(first.items.len(), 2);
    let next = oauth::list_applications(
        f.ctx(),
        &alice,
        ApplicationQuery::default(),
        PageRequest::after(first.next_cursor.clone().unwrap()).with_limit(10),
    )
    .await
    .unwrap();
    assert_eq!(next.items.len(), 3);
    assert!(next.next_cursor.is_none());
}
