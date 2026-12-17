//! E06.4: authentication and access decisions of git over HTTP.

use std::net::IpAddr;
use std::time::Duration;

use super::TestCtx;
use crate::git_auth::{self, GitCredentials, GitNeed};
use crate::instance::{self, UpdateInstanceSettings};
use crate::repos::{self, CreateRepository, RepoRef, Visibility};
use crate::security_log::{self, Outcome, SecurityLogQuery};
use crate::tokens::{self, CreateToken};
use crate::twofa::{self, totp};
use crate::users::{self, CreateUser, Password, UserRef};
use crate::{Actor, Error, PageRequest, Scopes, Timestamp, UserId};

static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
const PASSWORD: &str = "Tr0ub4dor&3";

struct F {
    t: TestCtx,
    alice: UserId,
    bob: UserId,
    admin: Actor,
}

fn ip(last: u8) -> Option<IpAddr> {
    Some(format!("192.0.2.{last}").parse().unwrap())
}

fn basic(login: &str, secret: &str) -> GitCredentials {
    GitCredentials::Basic {
        login: login.into(),
        secret: Password::new(secret),
    }
}

fn bearer(value: &str) -> GitCredentials {
    GitCredentials::Bearer(Password::new(value))
}

impl F {
    async fn new() -> Self {
        let t = TestCtx::new().await;
        let make = async |name: &str, is_admin: bool| {
            users::create_user(
                &t.ctx,
                &Actor::System,
                CreateUser {
                    name: name.into(),
                    email: format!("{name}@example.com"),
                    password: Some(PASSWORD.into()),
                    is_admin,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id
        };
        let alice = make("alice", false).await;
        let bob = make("bob", false).await;
        let root = make("root", true).await;
        let admin = users::user_actor(&t.ctx, &Actor::System, root.into())
            .await
            .unwrap();
        Self { t, alice, bob, admin }
    }

    async fn repo(&self, name: &str, visibility: Visibility) -> RepoRef {
        let owner = users::user_actor(&self.t.ctx, &Actor::System, self.alice.into())
            .await
            .unwrap();
        repos::create_repository(
            &self.t.ctx,
            &owner,
            CreateRepository {
                name: name.into(),
                visibility,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        RepoRef::name("alice", name)
    }

    async fn token(&self, user: UserId, scopes: &str, edit: impl FnOnce(&mut CreateToken)) -> String {
        let mut input = CreateToken {
            user: Some(user.into()),
            name: format!("t{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)),
            scopes: Scopes::parse(scopes).unwrap(),
            ..Default::default()
        };
        edit(&mut input);
        tokens::create_token(&self.t.ctx, &Actor::System, input)
            .await
            .unwrap()
            .secret
            .expose()
            .to_owned()
    }

    async fn access(&self, creds: &GitCredentials, repo: &RepoRef, need: GitNeed) -> Result<Actor, Error> {
        git_auth::access(&self.t.ctx, creds, ip(1), repo.clone(), need)
            .await
            .map(|a| a.actor)
    }

    async fn sign_in_log(&self, outcome: Outcome) -> Vec<crate::security_log::SecurityEntry> {
        security_log::list_instance_security_log(
            &self.t.ctx,
            &self.admin,
            SecurityLogQuery {
                kind: Some("auth.sign_in".into()),
                outcome: Some(outcome),
                ..Default::default()
            },
            PageRequest::first().with_limit(100),
        )
        .await
        .unwrap()
        .items
    }
}

#[tokio::test]
async fn public_repositories_are_read_without_credentials_but_not_pushed() {
    let f = F::new().await;
    let repo = f.repo("open", Visibility::Public).await;
    let none = GitCredentials::None;
    assert_eq!(f.access(&none, &repo, GitNeed::Fetch).await, Ok(Actor::Anonymous));
    // A push without credentials asks for them (401), it is not forbidden.
    assert_eq!(
        f.access(&none, &repo, GitNeed::Push).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn private_repositories_challenge_anonymous_clients_whether_or_not_they_exist() {
    let f = F::new().await;
    let repo = f.repo("secret", Visibility::Private).await;
    let none = GitCredentials::None;
    for need in [GitNeed::Fetch, GitNeed::Push] {
        assert_eq!(f.access(&none, &repo, need).await, Err(Error::Unauthenticated));
        let missing = RepoRef::name("alice", "nothing");
        assert_eq!(f.access(&none, &missing, need).await, Err(Error::Unauthenticated));
    }
    // The owner gets in with the password, and with a token as the password or as bearer.
    let creds = basic("alice", PASSWORD);
    let got = git_auth::access(&f.t.ctx, &creds, ip(1), repo.clone(), GitNeed::Push)
        .await
        .unwrap();
    assert_eq!(got.repository.full_name, "alice/secret");
    let token = f.token(f.alice, "write:repository", |_| {}).await;
    assert!(
        f.access(&basic("alice", &token), &repo, GitNeed::Push)
            .await
            .is_ok()
    );
    assert!(f.access(&bearer(&token), &repo, GitNeed::Push).await.is_ok());
    // E-mail address as the user name works like at the sign-in.
    assert!(
        f.access(&basic("alice@example.com", PASSWORD), &repo, GitNeed::Fetch)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn valid_credentials_without_access_are_not_found_or_forbidden() {
    let f = F::new().await;
    let private = f.repo("secret", Visibility::Private).await;
    let public = f.repo("open", Visibility::Public).await;
    let bob = basic("bob", PASSWORD);
    assert_eq!(
        f.access(&bob, &private, GitNeed::Fetch).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        f.access(&bob, &private, GitNeed::Push).await,
        Err(Error::NotFound)
    );
    assert!(f.access(&bob, &public, GitNeed::Fetch).await.is_ok());
    assert_eq!(
        f.access(&bob, &public, GitNeed::Push).await,
        Err(Error::Forbidden)
    );
}

#[tokio::test]
async fn wrong_credentials_are_unauthenticated_even_for_public_repositories() {
    let f = F::new().await;
    let repo = f.repo("open", Visibility::Public).await;
    for creds in [
        basic("alice", "wrong"),
        basic("nobody", PASSWORD),
        bearer("cove_0000000000000000000000000000000000000000"),
        bearer("junk"),
        GitCredentials::Malformed,
    ] {
        assert_eq!(
            f.access(&creds, &repo, GitNeed::Fetch).await,
            Err(Error::Unauthenticated),
            "{creds:?}"
        );
    }
}

#[tokio::test]
async fn token_scopes_decide_fetch_and_push() {
    let f = F::new().await;
    let repo = f.repo("secret", Visibility::Private).await;
    let read = f.token(f.alice, "read:repository", |_| {}).await;
    let write = f.token(f.alice, "write:repository", |_| {}).await;
    let all = f.token(f.alice, "all", |_| {}).await;
    let user_only = f.token(f.alice, "read:user", |_| {}).await;
    let read_only_flag = f.token(f.alice, "write:repository", |i| i.read_only = true).await;

    for (token, fetch, push) in [
        (&read, Ok(()), Err(Error::Forbidden)),
        (&write, Ok(()), Ok(())),
        (&all, Ok(()), Ok(())),
        (&read_only_flag, Ok(()), Err(Error::Forbidden)),
        // Without the scope the private repository does not exist for the token.
        (&user_only, Err(Error::NotFound), Err(Error::NotFound)),
    ] {
        for creds in [
            bearer(token),
            basic("alice", token),
            basic("", token),
            basic(token, ""),
        ] {
            let got = f.access(&creds, &repo, GitNeed::Fetch).await.map(|_| ());
            assert_eq!(got, fetch, "fetch {creds:?}");
            let got = f.access(&creds, &repo, GitNeed::Push).await.map(|_| ());
            assert_eq!(got, push, "push {creds:?}");
        }
    }
}

#[tokio::test]
async fn a_token_restricted_to_other_repositories_finds_nothing() {
    let f = F::new().await;
    let one = f.repo("one", Visibility::Private).await;
    let two = f.repo("two", Visibility::Private).await;
    let two_id = repos::get_repository(&f.t.ctx, &Actor::System, two.clone())
        .await
        .unwrap()
        .id;
    let token = f
        .token(f.alice, "write:repository", |i| {
            i.repositories = Some(vec![two_id])
        })
        .await;
    assert!(f.access(&bearer(&token), &two, GitNeed::Push).await.is_ok());
    assert_eq!(
        f.access(&bearer(&token), &one, GitNeed::Fetch).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn expired_and_revoked_tokens_are_refused() {
    let f = F::new().await;
    let repo = f.repo("open", Visibility::Public).await;
    let soon = f
        .token(f.alice, "all", |i| {
            i.expires_at = Some(Timestamp::from_unix_millis(
                super::T0.as_unix_millis() + 3_600_000,
            ));
        })
        .await;
    assert!(f.access(&bearer(&soon), &repo, GitNeed::Push).await.is_ok());
    f.t.clock.advance(Duration::from_secs(2 * 3600));
    assert_eq!(
        f.access(&bearer(&soon), &repo, GitNeed::Fetch).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        f.access(&basic("alice", &soon), &repo, GitNeed::Fetch).await,
        Err(Error::Unauthenticated)
    );

    let value = f.token(f.alice, "all", |_| {}).await;
    let id = tokens::find_by_value(&f.t.ctx, &value).await.unwrap().unwrap().id;
    tokens::revoke_token(&f.t.ctx, &Actor::System, id).await.unwrap();
    assert_eq!(
        f.access(&bearer(&value), &repo, GitNeed::Fetch).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn a_user_name_that_is_not_the_token_owner_is_refused() {
    let f = F::new().await;
    let repo = f.repo("open", Visibility::Public).await;
    let token = f.token(f.alice, "read:repository", |_| {}).await;
    assert!(
        f.access(&basic("ALICE", &token), &repo, GitNeed::Fetch)
            .await
            .is_ok()
    );
    assert!(f.access(&basic("", &token), &repo, GitNeed::Fetch).await.is_ok());
    assert_eq!(
        f.access(&basic("bob", &token), &repo, GitNeed::Fetch).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        f.access(&basic("nobody", &token), &repo, GitNeed::Fetch).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn placeholder_user_names_are_accepted_with_a_token() {
    let f = F::new().await;
    let repo = f.repo("open", Visibility::Public).await;
    let token = f.token(f.alice, "read:repository", |_| {}).await;
    for login in ["x-access-token", "X-Access-Token", "oauth2", "OAuth2"] {
        assert!(
            f.access(&basic(login, &token), &repo, GitNeed::Fetch)
                .await
                .is_ok(),
            "{login}"
        );
    }
    // A placeholder does not make a wrong token right.
    assert_eq!(
        f.access(&basic("oauth2", "cove_nonsense"), &repo, GitNeed::Fetch)
            .await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn unbound_tokens_work_at_every_interface() {
    let f = F::new().await;
    let repo = f.repo("open", Visibility::Public).await;
    // Tokens bound to the MCP endpoint are refused by the audience check (tested with the tokens); the unbound
    // token of the test above works everywhere. The audience check itself is tested with the tokens.
    let token = f.token(f.alice, "all", |_| {}).await;
    let actor = tokens::authenticate_token_for(&f.t.ctx, &token, "https://elsewhere.example/mcp")
        .await
        .unwrap();
    assert!(matches!(actor, Actor::Token(_)));
    assert!(f.access(&bearer(&token), &repo, GitNeed::Fetch).await.is_ok());
}

#[tokio::test]
async fn the_password_of_a_user_with_a_second_factor_is_refused_but_tokens_work() {
    let f = F::new().await;
    let repo = f.repo("secret", Visibility::Private).await;
    let alice = users::user_actor(&f.t.ctx, &Actor::System, f.alice.into())
        .await
        .unwrap();
    twofa::begin_totp(&f.t.ctx, &alice).await.unwrap();
    let row = cove_store::twofa::get_totp(f.t.store.reader(), f.alice)
        .await
        .unwrap()
        .unwrap();
    let secret = crate::twofa::testing::totp_secret(&f.t.ctx, &row.secret).await;
    let code = totp::code_at(&secret, totp::step_of(f.t.ctx.now().as_unix_millis()));
    twofa::confirm_totp(&f.t.ctx, &alice, &code).await.unwrap();

    assert_eq!(
        f.access(&basic("alice", PASSWORD), &repo, GitNeed::Fetch).await,
        Err(Error::Unauthenticated)
    );
    let token = f.token(f.alice, "write:repository", |_| {}).await;
    assert!(
        f.access(&basic("alice", &token), &repo, GitNeed::Push)
            .await
            .is_ok()
    );
    let log = f.sign_in_log(Outcome::Failed).await;
    assert_eq!(log[0].details["reason"], "second_factor_requires_token");
    assert_eq!(log[0].details["interface"], "git");
    assert_eq!(log[0].subject, Some(f.alice));
    // Bob has none: his password works.
    let _ = UserRef::Id(f.bob);
    let repo = f.repo("bobs", Visibility::Public).await;
    assert!(
        f.access(&basic("bob", PASSWORD), &repo, GitNeed::Fetch)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn failed_passwords_are_throttled_and_logged() {
    let f = F::new().await;
    let repo = f.repo("open", Visibility::Public).await;
    for _ in 0..crate::sessions::throttle::ACCOUNT_FREE {
        assert_eq!(
            f.access(&basic("alice", "wrong"), &repo, GitNeed::Fetch).await,
            Err(Error::Unauthenticated)
        );
    }
    // One more failure starts the block; then even the right password is not tried.
    assert_eq!(
        f.access(&basic("alice", "wrong"), &repo, GitNeed::Fetch).await,
        Err(Error::Unauthenticated)
    );
    assert!(matches!(
        f.access(&basic("alice", PASSWORD), &repo, GitNeed::Fetch).await,
        Err(Error::RateLimited { .. })
    ));
    // The block ends.
    f.t.clock.advance(Duration::from_secs(3));
    assert!(
        f.access(&basic("alice", PASSWORD), &repo, GitNeed::Fetch)
            .await
            .is_ok()
    );

    let failed = f.sign_in_log(Outcome::Failed).await;
    assert_eq!(failed.len(), 6);
    assert!(failed.iter().all(|e| e.details["interface"] == "git"));
    assert!(failed.iter().all(|e| !e.details.values().any(|v| v == "wrong")));
    assert_eq!(f.sign_in_log(Outcome::Blocked).await.len(), 1);
}

#[tokio::test]
async fn failed_tokens_are_throttled_per_client_address() {
    let f = F::new().await;
    let repo = f.repo("open", Visibility::Public).await;
    let bad = bearer("cove_0000000000000000000000000000000000000000");
    for _ in 0..=crate::sessions::throttle::ACCOUNT_FREE {
        let _ = git_auth::authenticate(&f.t.ctx, &bad, ip(9)).await;
    }
    let good = f.token(f.alice, "read:repository", |_| {}).await;
    let blocked = git_auth::access(&f.t.ctx, &bearer(&good), ip(9), repo.clone(), GitNeed::Fetch).await;
    assert!(matches!(blocked, Err(Error::RateLimited { .. })));
    // Another address is not affected.
    let other = git_auth::access(&f.t.ctx, &bearer(&good), ip(10), repo, GitNeed::Fetch).await;
    assert!(other.is_ok());
}

#[tokio::test]
async fn a_disabled_user_cannot_use_git() {
    let f = F::new().await;
    let repo = f.repo("open", Visibility::Public).await;
    let token = f.token(f.bob, "all", |_| {}).await;
    users::disable_user(&f.t.ctx, &f.admin, f.bob.into())
        .await
        .unwrap();
    assert_eq!(
        f.access(&bearer(&token), &repo, GitNeed::Fetch).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        f.access(&basic("bob", PASSWORD), &repo, GitNeed::Fetch).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn instances_that_require_sign_in_challenge_everyone_without_credentials() {
    let f = F::new().await;
    let repo = f.repo("open", Visibility::Public).await;
    instance::update_instance_settings(
        &f.t.ctx,
        &Actor::System,
        UpdateInstanceSettings {
            require_sign_in: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        f.access(&GitCredentials::None, &repo, GitNeed::Fetch).await,
        Err(Error::Unauthenticated)
    );
    assert!(
        f.access(&basic("bob", PASSWORD), &repo, GitNeed::Fetch)
            .await
            .is_ok()
    );
}
