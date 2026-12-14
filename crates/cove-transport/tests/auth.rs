//! The HTTP side of git authentication, through a tiny route that stands in for the fetch handler.

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64ct::{Base64, Encoding};
use cove_core::git_auth::GitNeed;
use cove_core::repos::{CreateRepository, RepoRef, Visibility};
use cove_core::users::CreateUser;
use cove_core::{Actor, Ctx, Scopes, repos, tokens, users};
use cove_test::TestServer;
use http::{Request, StatusCode, header};
use tower::ServiceExt;

async fn fetch(State(ctx): State<Ctx>, Path(name): Path<String>, headers: http::HeaderMap) -> Response {
    let client = Some("192.0.2.1".parse().unwrap());
    let repo = RepoRef::name("alice", name);
    match cove_transport::auth::authorize(&ctx, &headers, client, repo, GitNeed::Fetch).await {
        Ok(access) => format!("ok {}\n", access.repository.full_name).into_response(),
        Err(response) => response,
    }
}

async fn status(app: &Router, name: &str, authorization: Option<String>) -> (StatusCode, Response) {
    let mut request = Request::get(format!("/{name}"));
    if let Some(value) = authorization {
        request = request.header(header::AUTHORIZATION, value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    (response.status(), response)
}

fn basic(login: &str, secret: &str) -> String {
    format!(
        "Basic {}",
        Base64::encode_string(format!("{login}:{secret}").as_bytes())
    )
}

#[tokio::test]
async fn the_challenge_is_sent_only_when_needed() {
    let server = TestServer::start().await;
    let ctx = server.services().clone();
    for name in ["alice", "bob"] {
        users::create_user(
            &ctx,
            &Actor::System,
            CreateUser {
                name: name.into(),
                email: format!("{name}@example.com"),
                password: Some("Tr0ub4dor&3".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let alice = users::user_actor(&ctx, &Actor::System, "alice".to_owned().into())
        .await
        .unwrap();
    for (name, visibility) in [("open", Visibility::Public), ("secret", Visibility::Private)] {
        repos::create_repository(
            &ctx,
            &alice,
            CreateRepository {
                name: name.into(),
                visibility,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let token = tokens::create_token(
        &ctx,
        &alice,
        tokens::CreateToken {
            name: "git".into(),
            scopes: Scopes::parse("read:repository").unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let token = token.secret.expose().to_owned();

    let app = Router::new().route("/{name}", get(fetch)).with_state(ctx);

    // Anonymous: public works without a prompt, private asks for credentials.
    let (code, response) = status(&app, "open", None).await;
    assert_eq!(code, StatusCode::OK);
    assert!(response.headers().get(header::WWW_AUTHENTICATE).is_none());
    let (code, response) = status(&app, "secret", None).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    assert!(
        response.headers()[header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap()
            .starts_with("Basic realm=")
    );
    // Wrong credentials: 401, also for the public repository.
    for header_value in [
        basic("alice", "nope"),
        "Bearer cove_x".to_owned(),
        "Basic ???".to_owned(),
    ] {
        let (code, response) = status(&app, "open", Some(header_value)).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
    }
    // Right credentials.
    let (code, _) = status(&app, "secret", Some(basic("alice", "Tr0ub4dor&3"))).await;
    assert_eq!(code, StatusCode::OK);
    let (code, _) = status(&app, "secret", Some(basic("alice", &token))).await;
    assert_eq!(code, StatusCode::OK);
    let (code, _) = status(&app, "secret", Some(format!("Bearer {token}"))).await;
    assert_eq!(code, StatusCode::OK);
    // Valid credentials without access: 404, no challenge.
    let (code, response) = status(&app, "secret", Some(basic("bob", "Tr0ub4dor&3"))).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    assert!(!response.headers().contains_key(header::WWW_AUTHENTICATE));
    // Throttling answers 429 with Retry-After.
    for _ in 0..8 {
        status(&app, "open", Some(basic("carol", "nope"))).await;
    }
    let (code, response) = status(&app, "open", Some(basic("carol", "nope"))).await;
    assert_eq!(code, StatusCode::TOO_MANY_REQUESTS);
    assert!(response.headers().contains_key(header::RETRY_AFTER));
    server.shutdown().await;
}
