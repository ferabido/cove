//! The access token domain (E04.2): creation, permissions, enforcement of scopes, restriction and expiry,
//! and the rule that a token value never appears in logs.

use std::time::Duration;

use cove_store::count_queries;

use super::{T0, TestCtx};
use crate::repos::{self, CreateRepository, RepoRef, Visibility};
use crate::tokens::{self, CreateToken, CreatedToken, TokenInfo, TokenQuery};
use crate::users::{self, CreateUser, UserRef};
use crate::{
    Access, Actor, Error, FieldError, PageRequest, RepoId, Scope, ScopeCategory, Scopes, TokenId, UserActor,
    UserId, codes,
};

async fn make_user(t: &TestCtx, name: &str, is_admin: bool) -> UserId {
    users::create_user(
        &t.ctx,
        &Actor::System,
        CreateUser {
            name: name.to_owned(),
            email: format!("{name}@example.com"),
            is_admin,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id
}

async fn actor_of(t: &TestCtx, user: UserId) -> Actor {
    users::user_actor(&t.ctx, &Actor::System, user.into())
        .await
        .unwrap()
}

fn input(name: &str, scopes: &str) -> CreateToken {
    CreateToken {
        name: name.to_owned(),
        scopes: Scopes::parse(scopes).unwrap(),
        ..Default::default()
    }
}

async fn create(t: &TestCtx, actor: &Actor, input: CreateToken) -> Result<CreatedToken, Error> {
    tokens::create_token(&t.ctx, actor, input).await
}

/// A token for `user` made by `System`, and the actor it resolves to.
async fn token_actor(t: &TestCtx, user: UserId, input: CreateToken) -> (CreatedToken, Actor) {
    let created = create(
        t,
        &Actor::System,
        CreateToken {
            user: Some(user.into()),
            ..input
        },
    )
    .await
    .unwrap();
    let actor = tokens::authenticate_token(&t.ctx, created.secret.expose())
        .await
        .unwrap();
    (created, actor)
}

/// A repository of `owner`, made by that user.
async fn make_repo(t: &TestCtx, owner: UserId, name: &str, visibility: Visibility) -> RepoId {
    repos::create_repository(
        &t.ctx,
        &Actor::User(UserActor::new(owner, false)),
        CreateRepository {
            name: name.to_owned(),
            visibility,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id
}

fn later(secs: u64) -> cove_store::Timestamp {
    T0.checked_add(Duration::from_secs(secs)).unwrap()
}

async fn list(t: &TestCtx, actor: &Actor, user: Option<UserRef>) -> Result<Vec<TokenInfo>, Error> {
    Ok(
        tokens::list_tokens(&t.ctx, actor, TokenQuery { user }, PageRequest::first())
            .await?
            .items,
    )
}

#[tokio::test]
async fn a_created_token_has_the_documented_form_and_is_stored_only_as_a_hash() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let actor = actor_of(&t, alice).await;
    let created = create(&t, &actor, input("laptop", "write:repository, read:user"))
        .await
        .unwrap();

    let value = created.secret.expose();
    assert_eq!(value.len(), 45);
    assert!(value.starts_with("cove_"));
    assert!(value[5..].bytes().all(|b| b.is_ascii_alphanumeric()));
    let other = create(&t, &actor, input("other", "all")).await.unwrap();
    assert_ne!(value, other.secret.expose());

    let info = &created.token;
    assert_eq!(info.user, alice);
    assert_eq!(info.name, "laptop");
    assert_eq!(info.scopes.to_string(), "write:repository,read:user");
    assert_eq!(info.prefix, &value[..13]);
    assert_eq!(info.created_at, T0);
    assert_eq!(
        (info.expires_at, info.last_used_at, info.read_only),
        (None, None, false)
    );
    assert_eq!(info.repositories, None);

    // The database holds a SHA-256 hash (64 hex digits), not the value.
    let rows = cove_store::tokens::find_by_prefix(t.ctx.store().reader(), &value[5..13])
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].token_hash.len(), 64);
    assert!(rows[0].token_hash.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(!rows[0].token_hash.contains(&value[5..]));
}

#[tokio::test]
async fn listing_shows_tokens_without_values_in_pages() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let bob = make_user(&t, "bob", false).await;
    let actor = actor_of(&t, alice).await;
    let mut secrets = Vec::new();
    for name in ["a", "b", "c"] {
        secrets.push(create(&t, &actor, input(name, "read:user")).await.unwrap().secret);
    }
    create(
        &t,
        &Actor::System,
        CreateToken {
            user: Some(bob.into()),
            ..input("bobs", "all")
        },
    )
    .await
    .unwrap();

    let first = tokens::list_tokens(
        &t.ctx,
        &actor,
        TokenQuery::default(),
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(
        first.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    let rest = tokens::list_tokens(
        &t.ctx,
        &actor,
        TokenQuery::default(),
        PageRequest::after(first.next_cursor.clone().unwrap()).with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(
        rest.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        ["c"]
    );
    assert!(rest.next_cursor.is_none());

    let text = format!("{first:?}{rest:?}");
    for secret in &secrets {
        assert!(!text.contains(secret.expose()));
    }

    let ((), queries) = count_queries(async {
        list(&t, &actor, None).await.unwrap();
    })
    .await;
    assert!(queries <= 4, "{queries} queries");
}

#[tokio::test]
async fn creation_is_validated() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let actor = actor_of(&t, alice).await;

    let bad = CreateToken {
        name: "  ".into(),
        expires_at: Some(T0),
        repositories: Some(vec![]),
        ..Default::default()
    };
    assert_eq!(
        create(&t, &actor, bad).await.unwrap_err(),
        Error::Invalid {
            fields: vec![
                FieldError::new("name", codes::REQUIRED),
                FieldError::new("scopes", codes::REQUIRED),
                FieldError::new("expires_at", codes::IN_THE_PAST),
                FieldError::new("repositories", codes::REQUIRED),
            ]
        }
    );
    for (name, code) in [
        ("x".repeat(101), codes::TOO_LONG),
        ("a\nb".to_owned(), codes::INVALID),
    ] {
        assert_eq!(
            create(&t, &actor, input(&name, "all")).await.unwrap_err(),
            Error::invalid("name", code)
        );
    }
    // System must say whose token it is.
    assert_eq!(
        create(&t, &Actor::System, input("x", "all")).await.unwrap_err(),
        Error::invalid("user", codes::REQUIRED)
    );

    create(&t, &actor, input(" Laptop ", "all")).await.unwrap();
    assert_eq!(
        create(&t, &actor, input("laptop", "all")).await.unwrap_err(),
        Error::conflict(codes::NAME_TAKEN)
    );
    // Another user may use the name; a revoked token's name is free again.
    let bob = make_user(&t, "bob", false).await;
    create(&t, &actor_of(&t, bob).await, input("laptop", "all"))
        .await
        .unwrap();
    let id = list(&t, &actor, None).await.unwrap()[0].id;
    assert_eq!(list(&t, &actor, None).await.unwrap()[0].name, "Laptop");
    tokens::revoke_token(&t.ctx, &actor, id).await.unwrap();
    create(&t, &actor, input("laptop", "all")).await.unwrap();
}

#[tokio::test]
async fn who_may_manage_whose_tokens() {
    let t = TestCtx::new().await;
    let admin = make_user(&t, "root", true).await;
    let alice = make_user(&t, "alice", false).await;
    let bob = make_user(&t, "bob", false).await;
    let (alice_a, bob_a, admin_a) = (
        actor_of(&t, alice).await,
        actor_of(&t, bob).await,
        actor_of(&t, admin).await,
    );

    // Own tokens: yes. Others': only administrators and System.
    let for_bob = || CreateToken {
        user: Some(bob.into()),
        ..input("t", "read:user")
    };
    assert_eq!(
        create(&t, &Actor::Anonymous, input("x", "all"))
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        create(&t, &alice_a, for_bob()).await.unwrap_err(),
        Error::Forbidden
    );
    create(&t, &bob_a, for_bob()).await.unwrap();
    let by_admin = create(
        &t,
        &admin_a,
        CreateToken {
            name: "by-admin".into(),
            ..for_bob()
        },
    )
    .await
    .unwrap();
    assert_eq!(by_admin.token.user, bob);
    create(
        &t,
        &Actor::System,
        CreateToken {
            name: "by-system".into(),
            ..for_bob()
        },
    )
    .await
    .unwrap();

    assert_eq!(
        list(&t, &alice_a, Some(bob.into())).await.unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        list(&t, &Actor::Anonymous, None).await.unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(list(&t, &admin_a, Some("bob".into())).await.unwrap().len(), 3);
    assert_eq!(list(&t, &alice_a, None).await.unwrap().len(), 0);
    assert_eq!(list(&t, &Actor::System, Some(bob.into())).await.unwrap().len(), 3);
    assert_eq!(
        list(&t, &Actor::System, Some("nobody".into())).await.unwrap_err(),
        Error::NotFound
    );

    // Revoking: a stranger does not even learn that the token exists.
    let id = by_admin.token.id;
    assert_eq!(
        tokens::revoke_token(&t.ctx, &alice_a, id).await.unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        tokens::revoke_token(&t.ctx, &Actor::Anonymous, id)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        tokens::revoke_token(&t.ctx, &Actor::System, TokenId::new(999))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    tokens::revoke_token(&t.ctx, &admin_a, id).await.unwrap();
    assert_eq!(
        tokens::revoke_token(&t.ctx, &admin_a, id).await.unwrap_err(),
        Error::NotFound
    );
    assert_eq!(list(&t, &bob_a, None).await.unwrap().len(), 2);
}

#[tokio::test]
async fn token_actors_may_manage_tokens_within_their_own_rights() {
    let t = TestCtx::new().await;
    let admin = make_user(&t, "root", true).await;
    let alice = make_user(&t, "alice", false).await;
    let bob = make_user(&t, "bob", false).await;
    let made = [
        make_repo(&t, alice, "one", Visibility::Public).await,
        make_repo(&t, alice, "two", Visibility::Private).await,
        make_repo(&t, alice, "three", Visibility::Public).await,
    ];
    let repo = |n: usize| made[n - 1];

    // A read-only token cannot create or revoke tokens, even with `all`; it can list its user's.
    let (_, read_only) = token_actor(
        &t,
        alice,
        CreateToken {
            read_only: true,
            ..input("ro", "all")
        },
    )
    .await;
    assert!(read_only.is_read_only());
    assert_eq!(
        create(&t, &read_only, input("child", "read:user"))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(list(&t, &read_only, None).await.unwrap().len(), 1);
    let own = list(&t, &read_only, None).await.unwrap()[0].id;
    assert_eq!(
        tokens::revoke_token(&t.ctx, &read_only, own).await.unwrap_err(),
        Error::Forbidden
    );

    // Without `read:user` or `write:user` a token has no business with tokens.
    let (_, repo_only) = token_actor(&t, alice, input("repo", "write:repository")).await;
    assert_eq!(
        create(&t, &repo_only, input("child", "read:repository"))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(list(&t, &repo_only, None).await.unwrap_err(), Error::Forbidden);

    // A token cannot give what it lacks: scopes, and the repository restriction.
    let (_, wide) = token_actor(&t, alice, input("wide", "write:user,read:repository")).await;
    create(&t, &wide, input("c1", "read:repository")).await.unwrap();
    create(&t, &wide, input("c2", "read:user, read:repository"))
        .await
        .unwrap();
    for too_much in ["write:repository", "read:issue", "all"] {
        assert_eq!(
            create(&t, &wide, input("c3", too_much)).await.unwrap_err(),
            Error::Forbidden,
            "{too_much}"
        );
    }
    let (_, restricted) = token_actor(
        &t,
        alice,
        CreateToken {
            repositories: Some(vec![repo(1), repo(2)]),
            ..input("res", "write:user")
        },
    )
    .await;
    let narrower = CreateToken {
        repositories: Some(vec![repo(2)]),
        ..input("n", "read:user")
    };
    let child = create(&t, &restricted, narrower).await.unwrap();
    assert_eq!(child.token.repositories, Some(vec![repo(2)]));
    for repositories in [None, Some(vec![repo(2), repo(3)])] {
        let wider = CreateToken {
            repositories,
            ..input("w", "read:user")
        };
        assert_eq!(
            create(&t, &restricted, wider).await.unwrap_err(),
            Error::Forbidden
        );
    }

    // Others' tokens: only an administrator's token with the admin scope.
    let for_bob = |name: &str| CreateToken {
        user: Some(bob.into()),
        ..input(name, "read:user")
    };
    assert_eq!(
        create(&t, &wide, for_bob("b")).await.unwrap_err(),
        Error::Forbidden
    );
    let (_, admin_user) = token_actor(&t, admin, input("au", "write:user")).await;
    assert_eq!(
        create(&t, &admin_user, for_bob("b")).await.unwrap_err(),
        Error::Forbidden
    );
    let (_, admin_admin) = token_actor(&t, admin, input("aa", "write:admin,write:user,read:user")).await;
    create(&t, &admin_admin, for_bob("b")).await.unwrap();
    let (_, plain_admin_scope) = token_actor(&t, alice, input("pa", "write:admin,write:user")).await;
    assert_eq!(
        create(&t, &plain_admin_scope, for_bob("c")).await.unwrap_err(),
        Error::Forbidden
    );
}

#[tokio::test]
async fn authenticate_resolves_a_value_to_a_token_actor() {
    let t = TestCtx::new().await;
    let admin = make_user(&t, "root", true).await;
    let alice = make_user(&t, "alice", false).await;
    let first = make_repo(&t, alice, "first", Visibility::Private).await;
    let second = make_repo(&t, alice, "second", Visibility::Private).await;

    let created = create(
        &t,
        &Actor::System,
        CreateToken {
            user: Some(alice.into()),
            repositories: Some(vec![second, first]),
            read_only: true,
            ..input("ci", "write:repository,read:issue")
        },
    )
    .await
    .unwrap();
    // Authenticating does not depend on who asks; it needs no permission.
    let actor = tokens::authenticate_token(&t.ctx, created.secret.expose())
        .await
        .unwrap();
    let Actor::Token(token) = &actor else {
        panic!("not a token actor: {actor:?}")
    };
    assert_eq!(token.user(), alice);
    assert!(!token.is_admin());
    assert_eq!(token.token(), created.token.id);
    assert_eq!(token.scopes().to_string(), "read:issue,write:repository");
    assert_eq!(token.repositories(), Some(&[first, second][..]));
    assert!(token.read_only());

    let (_, admin_actor) = token_actor(&t, admin, input("a", "all")).await;
    let Actor::Token(token) = admin_actor else {
        panic!()
    };
    assert!(token.is_admin());
}

#[tokio::test]
async fn scope_restriction_and_read_only_are_enforced_on_the_resolved_actor() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let write = Scope::Category(Access::Write, ScopeCategory::Repository);
    let read = Scope::Category(Access::Read, ScopeCategory::Repository);
    let issue = Scope::Category(Access::Read, ScopeCategory::Issue);

    let (_, writer) = token_actor(&t, alice, input("w", "write:repository")).await;
    assert_eq!(writer.require_scope(write), Ok(()));
    assert_eq!(writer.require_scope(read), Ok(()));
    assert_eq!(writer.require_scope(issue), Err(Error::Forbidden));
    assert_eq!(writer.require_scope(Scope::All), Err(Error::Forbidden));

    let (_, reader) = token_actor(&t, alice, input("r", "read:repository")).await;
    assert_eq!(reader.require_scope(read), Ok(()));
    assert_eq!(reader.require_scope(write), Err(Error::Forbidden));

    let (_, read_only) = token_actor(
        &t,
        alice,
        CreateToken {
            read_only: true,
            ..input("ro", "all")
        },
    )
    .await;
    assert_eq!(read_only.require_scope(read), Ok(()));
    assert_eq!(read_only.require_scope(write), Err(Error::Forbidden));

    let (_, all) = token_actor(&t, alice, input("all", "all")).await;
    assert_eq!(all.require_scope(Scope::All), Ok(()));
    assert!(!all.is_read_only());

    let inside = make_repo(&t, alice, "inside", Visibility::Private).await;
    let restricted = CreateToken {
        repositories: Some(vec![inside]),
        ..input("rs", "all")
    };
    let (_, restricted) = token_actor(&t, alice, restricted).await;
    assert!(restricted.may_access_repository(inside));
    assert!(!restricted.may_access_repository(RepoId::new(inside.get() + 1)));
    assert!(all.may_access_repository(RepoId::new(inside.get() + 1)));
}

#[tokio::test]
async fn expiry_is_enforced() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let created = create(
        &t,
        &Actor::System,
        CreateToken {
            user: Some(alice.into()),
            expires_at: Some(later(3600)),
            ..input("temp", "all")
        },
    )
    .await
    .unwrap();
    assert_eq!(created.token.expires_at, Some(later(3600)));
    let value = created.secret.expose();

    t.clock.advance(Duration::from_secs(3599));
    tokens::authenticate_token(&t.ctx, value).await.unwrap();
    t.clock.advance(Duration::from_secs(1));
    assert_eq!(
        tokens::authenticate_token(&t.ctx, value).await.unwrap_err(),
        Error::Unauthenticated
    );
    t.clock.advance(Duration::from_secs(86_400));
    assert_eq!(
        tokens::authenticate_token(&t.ctx, value).await.unwrap_err(),
        Error::Unauthenticated
    );
    // An expired token is still listed, so its owner can see and revoke it.
    assert_eq!(
        list(&t, &Actor::System, Some(alice.into())).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn unknown_revoked_and_disabled_all_fail_the_same_way() {
    let t = TestCtx::new().await;
    make_user(&t, "root", true).await;
    let alice = make_user(&t, "alice", false).await;
    let (created, _) = token_actor(&t, alice, input("x", "all")).await;
    let value = created.secret.expose().to_owned();

    let mut forged = value.clone();
    forged.replace_range(44.., if value.ends_with('a') { "b" } else { "a" });
    let same_prefix_other_tail = forged;
    let unknown_prefix = format!("cove_{}", "Z".repeat(40));
    for bad in [
        String::new(),
        "cove_".into(),
        value[..44].to_owned(),
        format!("{value}x"),
        value.to_uppercase(),
        value.replace("cove_", "gitea"),
        format!("cove_{}!{}", &value[5..20], &value[21..]),
        same_prefix_other_tail,
        unknown_prefix,
    ] {
        assert_eq!(
            tokens::authenticate_token(&t.ctx, &bad).await.unwrap_err(),
            Error::Unauthenticated,
            "{bad}"
        );
    }

    // A disabled user's tokens stop working and work again when the user is enabled.
    users::disable_user(&t.ctx, &Actor::System, alice.into())
        .await
        .unwrap();
    assert_eq!(
        tokens::authenticate_token(&t.ctx, &value).await.unwrap_err(),
        Error::Unauthenticated
    );
    users::enable_user(&t.ctx, &Actor::System, alice.into())
        .await
        .unwrap();
    let actor = tokens::authenticate_token(&t.ctx, &value).await.unwrap();

    tokens::revoke_token(&t.ctx, &actor, created.token.id)
        .await
        .unwrap();
    assert_eq!(
        tokens::authenticate_token(&t.ctx, &value).await.unwrap_err(),
        Error::Unauthenticated
    );
    // Nothing is created for a disabled user.
    users::disable_user(&t.ctx, &Actor::System, alice.into())
        .await
        .unwrap();
    let again = CreateToken {
        user: Some(alice.into()),
        ..input("y", "all")
    };
    assert_eq!(
        create(&t, &Actor::System, again).await.unwrap_err(),
        Error::Forbidden
    );
}

#[tokio::test]
async fn last_used_is_written_at_most_once_a_minute() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let (created, _) = token_actor(&t, alice, input("x", "all")).await;
    let value = created.secret.expose();
    let last_used = || async { list(&t, &Actor::System, Some(alice.into())).await.unwrap()[0].last_used_at };

    // `token_actor` authenticated once, at T0.
    assert_eq!(last_used().await, Some(T0));
    t.clock.advance(Duration::from_secs(30));
    let ((), queries) = count_queries(async {
        tokens::authenticate_token(&t.ctx, value).await.unwrap();
    })
    .await;
    assert_eq!(last_used().await, Some(T0));
    assert!(queries <= 2, "{queries} queries, no write expected");

    t.clock.advance(Duration::from_secs(30));
    tokens::authenticate_token(&t.ctx, value).await.unwrap();
    assert_eq!(last_used().await, Some(later(60)));
}

#[tokio::test]
async fn debug_and_json_output_never_contain_the_token_value() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let mine = make_repo(&t, alice, "mine", Visibility::Private).await;
    let created = create(
        &t,
        &Actor::System,
        CreateToken {
            user: Some(alice.into()),
            repositories: Some(vec![mine]),
            expires_at: Some(later(60)),
            ..input("debugged", "write:repository,read:user")
        },
    )
    .await
    .unwrap();
    let random = created.secret.expose()[5..].to_owned();
    let actor = tokens::authenticate_token(&t.ctx, created.secret.expose())
        .await
        .unwrap();
    let page = tokens::list_tokens(&t.ctx, &actor, TokenQuery::default(), PageRequest::first())
        .await
        .unwrap();

    // Debug output of every token-related type, and of the context and actors that hold them.
    let debug = format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        created,
        created.secret,
        created.token,
        actor,
        page,
        input("n", "all"),
        TokenQuery::default(),
        t.ctx,
    );
    assert!(!debug.contains(&random), "{debug}");
    assert!(debug.contains("TokenSecret(***)"));
    // Lists never carry the value; only the creation result does (once).
    assert!(!serde_json::to_string(&page).unwrap().contains(&random));
    assert!(serde_json::to_string(&created).unwrap().contains(&random));
}

#[tokio::test]
async fn a_restriction_names_existing_repositories_the_owner_may_read() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let bob = make_user(&t, "bob", false).await;
    let admin = make_user(&t, "root", true).await;
    let mine = make_repo(&t, alice, "mine", Visibility::Private).await;
    let public = make_repo(&t, bob, "public", Visibility::Public).await;
    let secret = make_repo(&t, bob, "secret", Visibility::Private).await;
    let missing = RepoId::new(secret.get() + 100);
    let with = |name: &str, user: UserId, list: Vec<RepoId>| CreateToken {
        user: Some(user.into()),
        repositories: Some(list),
        ..input(name, "read:repository")
    };

    // A missing id and another user's private repository are refused with the very same error, also
    // when an administrator or `System` creates the token for the user (the owner's view counts).
    let unknown = Error::invalid("repositories", codes::UNKNOWN_REPOSITORY);
    for creator in [
        Actor::System,
        actor_of(&t, admin).await,
        actor_of(&t, alice).await,
    ] {
        assert_eq!(
            create(&t, &creator, with("a", alice, vec![missing]))
                .await
                .unwrap_err(),
            unknown
        );
        assert_eq!(
            create(&t, &creator, with("b", alice, vec![secret]))
                .await
                .unwrap_err(),
            unknown
        );
        assert_eq!(
            create(&t, &creator, with("c", alice, vec![mine, secret]))
                .await
                .unwrap_err(),
            unknown
        );
    }
    assert!(
        list(&t, &Actor::System, Some(alice.into()))
            .await
            .unwrap()
            .is_empty()
    );

    // Own repositories and public ones of others are fine; duplicates are removed.
    let made = create(
        &t,
        &Actor::System,
        with("ok", alice, vec![public, mine, public, mine]),
    )
    .await
    .unwrap();
    assert_eq!(made.token.repositories, Some(vec![mine, public]));
    // An administrator owner may read the private repository.
    create(&t, &Actor::System, with("adm", admin, vec![secret]))
        .await
        .unwrap();
    // So may a collaborator (E05.4), and every signed-in user an internal one.
    let internal = make_repo(&t, bob, "internal", Visibility::Internal).await;
    let mut tx = t.store.write().await.unwrap();
    cove_store::collaborators::insert(&mut tx, secret, alice, "read", T0)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let made = create(&t, &Actor::System, with("shared", alice, vec![secret, internal]))
        .await
        .unwrap();
    assert_eq!(made.token.repositories, Some(vec![secret, internal]));
}

#[tokio::test]
async fn deleting_the_only_repository_of_a_restricted_token_leaves_it_admitting_nothing() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let doomed = make_repo(&t, alice, "doomed", Visibility::Public).await;
    let kept = make_repo(&t, alice, "kept", Visibility::Public).await;
    let (only, _) = token_actor(
        &t,
        alice,
        CreateToken {
            repositories: Some(vec![doomed]),
            ..input("only", "all")
        },
    )
    .await;
    let (both, _) = token_actor(
        &t,
        alice,
        CreateToken {
            repositories: Some(vec![doomed, kept]),
            ..input("both", "all")
        },
    )
    .await;
    let (open, _) = token_actor(&t, alice, input("open", "all")).await;

    repos::delete_repository(
        &t.ctx,
        &Actor::User(UserActor::new(alice, false)),
        RepoRef::Id(doomed),
    )
    .await
    .unwrap();

    let only_actor = tokens::authenticate_token(&t.ctx, only.secret.expose())
        .await
        .unwrap();
    // Not unrestricted: restricted to nothing.
    let Actor::Token(token) = &only_actor else {
        panic!()
    };
    assert_eq!(token.repositories(), Some(&[][..]));
    assert!(!only_actor.may_access_repository(kept));
    assert!(!only_actor.may_access_repository(doomed));
    let listed = list(&t, &Actor::System, Some(alice.into())).await.unwrap();
    let find = |id: TokenId| listed.iter().find(|info| info.id == id).unwrap();
    assert_eq!(find(both.token.id).repositories, Some(vec![kept]));
    assert_eq!(find(open.token.id).repositories, None);

    // The token that keeps a repository keeps working; the unrestricted one still admits everything.
    let both_actor = tokens::authenticate_token(&t.ctx, both.secret.expose())
        .await
        .unwrap();
    assert!(both_actor.may_access_repository(kept));
    assert!(!both_actor.may_access_repository(RepoId::new(kept.get() + 50)));
    let open_actor = tokens::authenticate_token(&t.ctx, open.secret.expose())
        .await
        .unwrap();
    assert!(open_actor.may_access_repository(kept));
}
