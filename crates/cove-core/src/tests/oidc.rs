//! OpenID Connect (E04.4): discovery, ID tokens checked by an independent verifier (ring, not the crate
//! that signs), nonce, scope-dependent claims, userinfo, and the rotation of the signing keys.

use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use ring::digest;
use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use serde_json::{Value, json};

use super::repos::{Fixture, token, user};
use crate::oauth::oidc::{self, KEY_OVERLAP};
use crate::oauth::{
    self, AuthorizeRequest, ClientCredentials, CreateApplication, CreatedApplication, DecisionOutcome,
    IssuedTokens, TokenRequest, UserinfoError,
};
use crate::orgs::{self, CreateOrganization};
use crate::teams::{self, CreateTeam, Role, TeamMemberInput};
use crate::{Actor, Error};

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const REDIRECT: &str = "https://ci.example/cb";

fn b64(bytes: &[u8]) -> String {
    Base64UrlUnpadded::encode_string(bytes)
}

fn unb64(text: &str) -> Vec<u8> {
    Base64UrlUnpadded::decode_vec(text).unwrap()
}

/// What a relying party does: finds the key by `kid` in the JWKS, checks the signature over
/// `header.payload` (ES256: fixed-size r||s over SHA-256) and returns the header and the claims.
fn verify(jwt: &str, jwks: &Value) -> Result<(Value, Value), String> {
    let parts: Vec<&str> = jwt.split('.').collect();
    let [header, payload, signature] = parts[..] else {
        return Err("not a compact JWS".into());
    };
    let header_json: Value = serde_json::from_slice(&unb64(header)).map_err(|e| e.to_string())?;
    assert_eq!(header_json["alg"], "ES256");
    let kid = header_json["kid"].as_str().ok_or("no kid")?;
    let key = jwks["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|key| key["kid"] == kid)
        .ok_or("the key is not published")?;
    assert_eq!(
        (key["kty"].as_str(), key["crv"].as_str()),
        (Some("EC"), Some("P-256"))
    );
    assert!(key.get("d").is_none(), "a private member in the JWK");
    let mut point = vec![4u8];
    point.extend(unb64(key["x"].as_str().unwrap()));
    point.extend(unb64(key["y"].as_str().unwrap()));
    let public = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point);
    public
        .verify(format!("{header}.{payload}").as_bytes(), &unb64(signature))
        .map_err(|_| "bad signature".to_owned())?;
    let claims = serde_json::from_slice(&unb64(payload)).map_err(|e| e.to_string())?;
    Ok((header_json, claims))
}

async fn register(f: &Fixture) -> CreatedApplication {
    oauth::create_application(
        f.ctx(),
        &user(f.alice, false),
        CreateApplication {
            name: "CI".to_owned(),
            redirect_uris: vec![REDIRECT.to_owned()],
            confidential: true,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn request(client_id: &str, scope: &str, nonce: Option<&str>) -> AuthorizeRequest {
    AuthorizeRequest {
        client_id: client_id.to_owned(),
        redirect_uri: Some(REDIRECT.to_owned()),
        response_type: Some("code".to_owned()),
        scope: Some(scope.to_owned()),
        code_challenge: Some(b64(digest::digest(&digest::SHA256, VERIFIER.as_bytes()).as_ref())),
        code_challenge_method: Some("S256".to_owned()),
        nonce: nonce.map(str::to_owned),
        ..Default::default()
    }
}

fn credentials(app: &CreatedApplication) -> ClientCredentials {
    ClientCredentials {
        client_id: Some(app.application.client_id.clone()),
        client_secret: app.secret.as_ref().map(|s| s.expose().to_owned()),
    }
}

async fn sign_in(f: &Fixture, app: &CreatedApplication, scope: &str, nonce: Option<&str>) -> IssuedTokens {
    let actor = user(f.alice, false);
    let id = oauth::begin_authorization(f.ctx(), &actor, request(&app.application.client_id, scope, nonce))
        .await
        .unwrap();
    let DecisionOutcome::Approved(code) = oauth::decide_authorization(f.ctx(), &actor, &id, true)
        .await
        .unwrap()
        .outcome
    else {
        panic!("approved")
    };
    oauth::issue_tokens(
        f.ctx(),
        TokenRequest {
            client: credentials(app),
            grant_type: "authorization_code".to_owned(),
            code: Some(code.expose().to_owned()),
            redirect_uri: Some(REDIRECT.to_owned()),
            code_verifier: Some(VERIFIER.to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn refresh(f: &Fixture, app: &CreatedApplication, token: &str, scope: Option<&str>) -> IssuedTokens {
    oauth::issue_tokens(
        f.ctx(),
        TokenRequest {
            client: credentials(app),
            grant_type: "refresh_token".to_owned(),
            refresh_token: Some(token.to_owned()),
            scope: scope.map(str::to_owned),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

/// alice is in the organization `acme` (its owners team and the team `dev`).
async fn alice_in_acme(f: &Fixture) {
    let actor = user(f.alice, false);
    orgs::create_organization(
        f.ctx(),
        &actor,
        CreateOrganization {
            name: "acme".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let team = teams::create_team(f.ctx(), &actor, CreateTeam::new("acme", "dev", Role::Write))
        .await
        .unwrap();
    teams::add_team_member(
        f.ctx(),
        &actor,
        TeamMemberInput {
            team: team.id.into(),
            user: f.alice.into(),
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn the_discovery_document_names_the_endpoints_and_what_is_supported() {
    let doc = oidc::discovery_document("https://git.example.org/");
    assert_eq!(doc["issuer"], "https://git.example.org");
    assert_eq!(
        doc["authorization_endpoint"],
        "https://git.example.org/login/oauth/authorize"
    );
    assert_eq!(
        doc["token_endpoint"],
        "https://git.example.org/login/oauth/access_token"
    );
    assert_eq!(
        doc["userinfo_endpoint"],
        "https://git.example.org/login/oauth/userinfo"
    );
    assert_eq!(doc["jwks_uri"], "https://git.example.org/login/oauth/keys");
    assert_eq!(doc["response_types_supported"], json!(["code"]));
    assert_eq!(doc["subject_types_supported"], json!(["public"]));
    assert_eq!(doc["id_token_signing_alg_values_supported"], json!(["ES256"]));
    assert_eq!(doc["code_challenge_methods_supported"], json!(["S256"]));
    let scopes = doc["scopes_supported"].as_array().unwrap();
    for name in ["openid", "profile", "email", "groups", "read:repository"] {
        assert!(scopes.contains(&json!(name)), "{name}");
    }
    let claims = doc["claims_supported"].as_array().unwrap();
    for name in [
        "sub",
        "email",
        "email_verified",
        "groups",
        "at_hash",
        "nonce",
        "auth_time",
    ] {
        assert!(claims.contains(&json!(name)), "{name}");
    }
}

#[tokio::test]
async fn an_id_token_verifies_against_the_published_keys_and_carries_the_nonce() {
    let f = Fixture::new().await;
    alice_in_acme(&f).await;
    let app = register(&f).await;
    let issued = sign_in(&f, &app, "openid profile email groups", Some("n-0S6_WzA2Mj")).await;
    assert_eq!(issued.scope(), "openid profile email groups");
    let jwks = oidc::published_jwks(f.ctx()).await.unwrap();
    let (header, claims) = verify(issued.id_token.as_ref().unwrap().expose(), &jwks).unwrap();
    assert_eq!(header["typ"], "JWT");

    let now = f.ctx().now().as_unix_millis() / 1000;
    assert_eq!(claims["iss"], f.ctx().base_url().as_str());
    assert_eq!(claims["sub"], f.alice.get().to_string());
    assert_eq!(claims["aud"], app.application.client_id.as_str());
    assert_eq!(claims["iat"], now);
    assert_eq!(claims["exp"], now + 3600);
    assert_eq!(claims["auth_time"], now);
    assert_eq!(claims["nonce"], "n-0S6_WzA2Mj");
    let at_hash = digest::digest(&digest::SHA256, issued.access_token.expose().as_bytes());
    assert_eq!(claims["at_hash"], b64(&at_hash.as_ref()[..16]));
    assert_eq!(claims["preferred_username"], "alice");
    assert_eq!(claims["name"], "alice");
    assert_eq!(claims["email"], "alice@example.com");
    assert_eq!(claims["email_verified"], true);
    assert!(claims["picture"].as_str().unwrap().ends_with("/-/avatar/alice"));
    let groups = claims["groups"].as_array().unwrap();
    for group in ["acme", "acme:dev"] {
        assert!(groups.contains(&json!(group)), "{group} in {groups:?}");
    }

    // A tampered token does not verify.
    let jwt = issued.id_token.as_ref().unwrap().expose();
    let (head, rest) = jwt.split_once('.').unwrap();
    let (payload, signature) = rest.split_once('.').unwrap();
    let forged = b64(&serde_json::to_vec(&{
        let mut c = claims.clone();
        c["sub"] = json!("999");
        c
    })
    .unwrap());
    assert_ne!(forged, payload);
    assert!(verify(&format!("{head}.{forged}.{signature}"), &jwks).is_err());
}

#[tokio::test]
async fn the_claims_depend_on_the_granted_scopes() {
    let f = Fixture::new().await;
    alice_in_acme(&f).await;
    let app = register(&f).await;
    let jwks = oidc::published_jwks(f.ctx()).await.unwrap();

    let only_openid = sign_in(&f, &app, "openid", None).await;
    let (_, claims) = verify(only_openid.id_token.as_ref().unwrap().expose(), &jwks).unwrap();
    for absent in [
        "email",
        "email_verified",
        "name",
        "preferred_username",
        "picture",
        "groups",
        "nonce",
    ] {
        assert!(claims.get(absent).is_none(), "{absent}");
    }
    assert!(claims["sub"].is_string());

    let email_only = sign_in(&f, &app, "openid email", None).await;
    let (_, claims) = verify(email_only.id_token.as_ref().unwrap().expose(), &jwks).unwrap();
    assert_eq!(claims["email"], "alice@example.com");
    assert!(claims.get("groups").is_none() && claims.get("name").is_none());

    let groups_only = sign_in(&f, &app, "openid groups", None).await;
    let (_, claims) = verify(groups_only.id_token.as_ref().unwrap().expose(), &jwks).unwrap();
    assert!(claims.get("groups").is_some() && claims.get("email").is_none());

    // No `openid`: no ID token, whatever else was asked for.
    let plain = sign_in(&f, &app, "read:user email", None).await;
    assert!(plain.id_token.is_none());
}

#[tokio::test]
async fn userinfo_answers_with_openid_only() {
    let f = Fixture::new().await;
    alice_in_acme(&f).await;
    let app = register(&f).await;

    let full = sign_in(&f, &app, "openid profile email groups", None).await;
    let info = oidc::userinfo(f.ctx(), full.access_token.expose()).await.unwrap();
    assert_eq!(info["sub"], f.alice.get().to_string());
    assert_eq!(info["email"], "alice@example.com");
    assert_eq!(info["preferred_username"], "alice");
    assert!(info["groups"].as_array().unwrap().contains(&json!("acme")));

    // The access token of an `openid`-only grant opens the userinfo endpoint and nothing more.
    let minimal = sign_in(&f, &app, "openid", None).await;
    assert_eq!(
        oidc::userinfo(f.ctx(), minimal.access_token.expose())
            .await
            .unwrap(),
        json!({"sub": f.alice.get().to_string()})
    );
    assert!(minimal.scopes.is_empty());
    // Without `openid` in the grant, and for a token made by hand: insufficient scope.
    let api_only = sign_in(&f, &app, "read:user email", None).await;
    assert_eq!(
        oidc::userinfo(f.ctx(), api_only.access_token.expose())
            .await
            .unwrap_err(),
        UserinfoError::InsufficientScope
    );
    let by_hand = crate::tokens::create_token(
        f.ctx(),
        &user(f.alice, false),
        crate::tokens::CreateToken {
            name: "mine".to_owned(),
            scopes: crate::Scopes::ALL,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        oidc::userinfo(f.ctx(), by_hand.secret.expose())
            .await
            .unwrap_err(),
        UserinfoError::InsufficientScope
    );
    // An unknown, an expired and a revoked token.
    assert_eq!(
        oidc::userinfo(f.ctx(), "nonsense").await.unwrap_err(),
        UserinfoError::InvalidToken
    );
    oauth::revoke(f.ctx(), credentials(&app), full.access_token.expose())
        .await
        .unwrap();
    assert_eq!(
        oidc::userinfo(f.ctx(), full.access_token.expose())
            .await
            .unwrap_err(),
        UserinfoError::InvalidToken
    );
    f.t.clock.advance(Duration::from_secs(3601));
    assert_eq!(
        oidc::userinfo(f.ctx(), minimal.access_token.expose())
            .await
            .unwrap_err(),
        UserinfoError::InvalidToken
    );
}

#[tokio::test]
async fn a_refresh_issues_a_new_id_token_and_keeps_the_identity_scopes() {
    let f = Fixture::new().await;
    let app = register(&f).await;
    let issued = sign_in(&f, &app, "openid email read:user", Some("abc")).await;
    f.t.clock.advance(Duration::from_secs(10));
    let again = refresh(&f, &app, issued.refresh_token.expose(), None).await;
    let jwks = oidc::published_jwks(f.ctx()).await.unwrap();
    let (_, claims) = verify(again.id_token.as_ref().unwrap().expose(), &jwks).unwrap();
    assert_eq!(claims["email"], "alice@example.com");
    // The nonce belongs to the authorization request, not to the refresh; auth_time stays.
    assert!(claims.get("nonce").is_none());
    assert_eq!(claims["auth_time"], f.ctx().now().as_unix_millis() / 1000 - 10);
    // Narrowing the API scopes is fine; naming an identity scope the grant lacks is not.
    let narrowed = refresh(&f, &app, again.refresh_token.expose(), Some("openid")).await;
    assert!(narrowed.scopes.is_empty());
    let wider = oauth::issue_tokens(
        f.ctx(),
        TokenRequest {
            client: credentials(&app),
            grant_type: "refresh_token".to_owned(),
            refresh_token: Some(narrowed.refresh_token.expose().to_owned()),
            scope: Some("openid groups".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(wider.code, "invalid_scope");
}

#[tokio::test]
async fn a_malformed_nonce_is_refused() {
    let f = Fixture::new().await;
    let app = register(&f).await;
    let actor = user(f.alice, false);
    for nonce in ["".to_owned(), "a\nb".to_owned(), "x".repeat(513)] {
        let result = oauth::begin_authorization(
            f.ctx(),
            &actor,
            request(&app.application.client_id, "openid", Some(&nonce)),
        )
        .await;
        assert!(result.is_err(), "{nonce:?}");
    }
}

#[tokio::test]
async fn rotation_keeps_old_tokens_verifiable_during_the_overlap() {
    let f = Fixture::new().await;
    let app = register(&f).await;
    let before = sign_in(&f, &app, "openid", None).await;
    let old_jwt = before.id_token.unwrap();
    let first = oidc::published_jwks(f.ctx()).await.unwrap();
    assert_eq!(first["keys"].as_array().unwrap().len(), 1);

    f.t.clock.advance(Duration::from_secs(60));
    let new_key = oidc::rotate_signing_key(&f.t.ctx, &Actor::System).await.unwrap();
    let after = oidc::published_jwks(f.ctx()).await.unwrap();
    let kids: Vec<&str> = after["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key["kid"].as_str().unwrap())
        .collect();
    assert_eq!(kids.len(), 2);
    assert_eq!(kids[0], new_key.kid, "the active key comes first");
    // The old token still verifies; a new token is signed with the new key.
    let (header, _) = verify(old_jwt.expose(), &after).unwrap();
    assert_ne!(header["kid"], new_key.kid.as_str());
    let fresh = sign_in(&f, &app, "openid", None).await;
    let (header, _) = verify(fresh.id_token.as_ref().unwrap().expose(), &after).unwrap();
    assert_eq!(header["kid"], new_key.kid.as_str());

    // After the overlap the old key is gone from the set (and a token signed with it no longer verifies).
    f.t.clock.advance(KEY_OVERLAP + Duration::from_secs(1));
    let later = oidc::published_jwks(f.ctx()).await.unwrap();
    assert_eq!(later["keys"].as_array().unwrap().len(), 1);
    assert!(verify(old_jwt.expose(), &later).is_err());
    // The listing tells the keys apart.
    let listed = oidc::list_signing_keys(f.ctx(), &Actor::System).await.unwrap();
    assert_eq!(listed[0].kid, new_key.kid);
    assert!(listed[0].retired_at.is_none());
}

#[tokio::test]
async fn only_administrators_manage_the_keys() {
    let f = Fixture::new().await;
    for actor in [
        user(f.alice, false),
        Actor::Anonymous,
        token(f.alice, false, "all", None, false),
    ] {
        assert!(oidc::rotate_signing_key(f.ctx(), &actor).await.is_err());
        assert!(oidc::list_signing_keys(f.ctx(), &actor).await.is_err());
    }
    assert_eq!(
        oidc::rotate_signing_key(f.ctx(), &user(f.alice, false))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    // A token of an administrator needs the administration scopes, and a read-only one cannot rotate.
    assert!(
        oidc::list_signing_keys(f.ctx(), &token(f.admin, true, "read:admin", None, false))
            .await
            .is_ok()
    );
    assert_eq!(
        oidc::rotate_signing_key(f.ctx(), &token(f.admin, true, "read:admin", None, false))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert!(
        oidc::rotate_signing_key(f.ctx(), &user(f.admin, true))
            .await
            .is_ok()
    );
    assert!(
        oidc::rotate_signing_key(f.ctx(), &token(f.admin, true, "write:admin", None, false))
            .await
            .is_ok()
    );
    assert_eq!(
        oidc::list_signing_keys(f.ctx(), &Actor::System)
            .await
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn private_keys_never_appear_in_a_response_or_a_debug_print() {
    let f = Fixture::new().await;
    let app = register(&f).await;
    let issued = sign_in(&f, &app, "openid profile email groups", Some("n")).await;
    oidc::rotate_signing_key(f.ctx(), &Actor::System).await.unwrap();
    let jwks = oidc::published_jwks(f.ctx()).await.unwrap();
    let keys = oidc::list_signing_keys(f.ctx(), &Actor::System).await.unwrap();
    let info = oidc::userinfo(f.ctx(), issued.access_token.expose())
        .await
        .unwrap();

    let stored = cove_store::oidc::list_keys(f.ctx().store().reader())
        .await
        .unwrap();
    assert_eq!(stored.len(), 2);
    let everything = format!(
        "{jwks} {} {info} {keys:?} {issued:?} {:?} {stored:?}",
        oidc::discovery_document(&f.ctx().base_url()),
        issued.id_token
    );
    for row in &stored {
        let secret = &row.private_key;
        assert_eq!(secret.len(), 32);
        let hex: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        for form in [hex, b64(secret), format!("{secret:?}")] {
            assert!(!everything.contains(&form), "a private key is printed");
        }
    }
    assert!(!issued.id_token.as_ref().unwrap().expose().is_empty());
    assert!(!everything.contains(issued.id_token.as_ref().unwrap().expose()));
    assert!(!jwks.to_string().contains("\"d\""));
}
