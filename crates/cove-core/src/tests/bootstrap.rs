//! The first administrator of an instance (E04.3): the bootstrap with its token, the refusal of a second
//! bootstrap and `create_admin`.

use super::TestCtx;
use crate::tokens::{self, TokenQuery};
use crate::users::{self, BOOTSTRAP_TOKEN_NAME, CreateUser, Password, UserQuery};
use crate::{Access, Actor, Error, FieldError, PageRequest, Scope, ScopeCategory, UserActor, codes};

fn input(name: &str) -> CreateUser {
    CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(Password::new("a long bootstrap passphrase")),
        ..Default::default()
    }
}

#[tokio::test]
async fn bootstrap_creates_the_first_administrator_with_a_token_of_scope_all() {
    let t = TestCtx::new().await;
    assert!(!users::admin_exists(&t.ctx, &Actor::Anonymous).await.unwrap());

    let created = users::bootstrap_admin(&t.ctx, &Actor::System, input("root"))
        .await
        .unwrap();
    assert_eq!(created.user.name, "root");
    assert!(created.user.private.as_ref().unwrap().is_admin);
    let token = created.token.expect("the bootstrap returns its token");
    assert_eq!(token.token.name, BOOTSTRAP_TOKEN_NAME);
    assert_eq!(token.token.user, created.user.id);
    assert_eq!(token.token.scopes.to_vec(), [Scope::All]);
    assert!(users::admin_exists(&t.ctx, &Actor::Anonymous).await.unwrap());

    // The token acts as the administrator with every scope.
    let actor = tokens::authenticate_token(&t.ctx, token.secret.expose())
        .await
        .unwrap();
    let Actor::Token(token_actor) = &actor else {
        panic!("{actor:?}")
    };
    assert_eq!(token_actor.user(), created.user.id);
    assert!(token_actor.is_admin());
    assert!(token_actor.permits(ScopeCategory::Admin, Access::Write));
    let listed = users::list_users(&t.ctx, &actor, UserQuery::default(), PageRequest::first())
        .await
        .unwrap();
    assert!(
        listed.items[0].private.is_some(),
        "an administrator's token sees private fields"
    );
    let tokens = tokens::list_tokens(&t.ctx, &actor, TokenQuery::default(), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(tokens.items.len(), 1);
}

#[tokio::test]
async fn a_second_bootstrap_is_refused() {
    let t = TestCtx::new().await;
    users::bootstrap_admin(&t.ctx, &Actor::System, input("root"))
        .await
        .unwrap();
    assert_eq!(
        users::bootstrap_admin(&t.ctx, &Actor::System, input("other"))
            .await
            .unwrap_err(),
        Error::conflict(codes::ADMIN_EXISTS)
    );
    // Nothing of the refused bootstrap was written.
    assert_eq!(
        users::get_user(&t.ctx, &Actor::System, "other".into()).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn bootstrap_is_for_the_system_only() {
    let t = TestCtx::new().await;
    assert_eq!(
        users::bootstrap_admin(&t.ctx, &Actor::Anonymous, input("root")).await,
        Err(Error::Unauthenticated)
    );
    let someone = users::create_user(&t.ctx, &Actor::System, input("someone"))
        .await
        .unwrap();
    let user = Actor::User(UserActor::new(someone.id, false));
    assert_eq!(
        users::bootstrap_admin(&t.ctx, &user, input("root")).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        users::create_admin(&t.ctx, &user, input("root")).await,
        Err(Error::Forbidden)
    );
    assert!(!users::admin_exists(&t.ctx, &Actor::System).await.unwrap());
}

#[tokio::test]
async fn bootstrap_validates_like_create_user_and_writes_nothing_on_errors() {
    let t = TestCtx::new().await;
    let invalid = CreateUser {
        name: "bad name".into(),
        email: String::new(),
        ..Default::default()
    };
    assert_eq!(
        users::bootstrap_admin(&t.ctx, &Actor::System, invalid).await,
        Err(Error::Invalid {
            fields: vec![
                FieldError::new("name", codes::INVALID),
                FieldError::new("email", codes::REQUIRED)
            ]
        })
    );
    users::create_user(&t.ctx, &Actor::System, input("taken"))
        .await
        .unwrap();
    assert_eq!(
        users::bootstrap_admin(&t.ctx, &Actor::System, input("taken")).await,
        Err(Error::conflict(codes::NAME_TAKEN))
    );
    assert!(!users::admin_exists(&t.ctx, &Actor::System).await.unwrap());
}

#[tokio::test]
async fn create_admin_gives_only_the_first_administrator_a_token() {
    let t = TestCtx::new().await;
    let first = users::create_admin(&t.ctx, &Actor::System, input("first"))
        .await
        .unwrap();
    assert!(first.token.is_some());
    let second = users::create_admin(&t.ctx, &Actor::System, input("second"))
        .await
        .unwrap();
    assert!(second.token.is_none());
    assert!(second.user.private.as_ref().unwrap().is_admin);

    // Administrators may create administrators too.
    let admin = Actor::User(UserActor::new(first.user.id, true));
    let third = users::create_admin(&t.ctx, &admin, input("third")).await.unwrap();
    assert!(third.token.is_none());
}
