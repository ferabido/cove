//! First-run setup (E04.5): the token, the administrator, the instance name and the base URL.

use super::TestCtx;
use crate::setup::{self, SetupInput, SetupToken};
use crate::users::{self, CreateUser, Password};
use crate::{Actor, Ctx, DEFAULT_INSTANCE_NAME, Error, FieldError, codes};

fn input(token: &str) -> SetupInput {
    SetupInput {
        token: token.to_owned(),
        admin: CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            password: Some(Password::new("a long setup passphrase")),
            ..Default::default()
        },
        instance_name: Some("Example forge".into()),
        base_url: Some("https://git.example.org/".into()),
    }
}

fn fields(error: Error) -> Vec<FieldError> {
    let Error::Invalid { fields } = error else {
        panic!("{error:?}")
    };
    fields
}

#[tokio::test]
async fn the_setup_creates_the_administrator_and_stores_the_identity() {
    let t = TestCtx::new().await;
    let token = SetupToken::generate().unwrap();
    assert!(setup::setup_needed(&t.ctx).await.unwrap());
    assert_eq!(t.ctx.instance_name(), DEFAULT_INSTANCE_NAME);

    let created = setup::complete_setup(&t.ctx, &token, input(&token.expose().to_lowercase()))
        .await
        .unwrap();
    assert!(created.user.private.as_ref().unwrap().is_admin);
    assert!(!setup::setup_needed(&t.ctx).await.unwrap());
    assert_eq!(t.ctx.instance_name(), "Example forge");
    assert_eq!(t.ctx.base_url(), "https://git.example.org");

    // A new context on the same database reads the identity back; an explicit base URL still wins.
    let again = Ctx::builder(t.store.clone())
        .fallback_base_url("http://localhost:1")
        .build()
        .await
        .unwrap();
    assert_eq!(again.instance_name(), "Example forge");
    assert_eq!(again.base_url(), "https://git.example.org");
    let explicit = Ctx::builder(t.store.clone())
        .base_url("http://configured:1")
        .build()
        .await
        .unwrap();
    assert_eq!(explicit.base_url(), "http://configured:1");

    // Over: a second setup is refused, even with the right token.
    let second = setup::complete_setup(&t.ctx, &token, input(token.expose())).await;
    assert!(matches!(second, Err(Error::Conflict { code }) if code == codes::ADMIN_EXISTS));
}

#[tokio::test]
async fn a_wrong_token_or_input_creates_nothing() {
    let t = TestCtx::new().await;
    let token = SetupToken::generate().unwrap();

    let wrong = setup::complete_setup(&t.ctx, &token, input("AAAAA-BBBBB")).await;
    assert_eq!(
        fields(wrong.unwrap_err()),
        [FieldError::new("token", codes::INCORRECT)]
    );

    let mut bad = input(token.expose());
    bad.instance_name = Some("x".repeat(61));
    bad.base_url = Some("git.example.org".into());
    let errors = fields(setup::complete_setup(&t.ctx, &token, bad).await.unwrap_err());
    assert_eq!(
        errors,
        [
            FieldError::new("instance_name", codes::TOO_LONG),
            FieldError::new("base_url", codes::INVALID)
        ]
    );
    assert!(!users::admin_exists(&t.ctx, &Actor::Anonymous).await.unwrap());
    assert_eq!(t.ctx.instance_name(), DEFAULT_INSTANCE_NAME);

    // The identity is optional.
    let mut plain = input(token.expose());
    plain.instance_name = None;
    plain.base_url = Some(String::new());
    setup::complete_setup(&t.ctx, &token, plain).await.unwrap();
    assert_eq!(t.ctx.instance_name(), DEFAULT_INSTANCE_NAME);
}
