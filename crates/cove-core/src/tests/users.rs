//! The users domain: the sample command and query of the conventions (E03.1).

use std::sync::{Arc, Mutex};

use cove_store::count_queries;

use super::{T0, TEST_PARAMS, TestCtx};
use crate::events::{Envelope, Event, EventBus};
use crate::users::{
    self, CreateUser, Credentials, Password, PasswordParams, SetPassword, UpdateUser, User, UserQuery,
    UserState,
};
use crate::{
    Actor, ActorRef, Error, FieldError, PageRequest, Scopes, TokenActor, TokenId, UserActor, UserId, codes,
};

fn create(name: &str) -> CreateUser {
    CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        ..Default::default()
    }
}

async fn create_as_system(t: &TestCtx, name: &str) -> User {
    users::create_user(&t.ctx, &Actor::System, create(name))
        .await
        .unwrap()
}

fn user(id: UserId, is_admin: bool) -> Actor {
    Actor::User(UserActor::new(id, is_admin))
}

fn token(id: UserId, is_admin: bool, scopes: &str) -> Actor {
    Actor::Token(TokenActor::new(
        id,
        is_admin,
        TokenId::new(99),
        Scopes::parse(scopes).unwrap(),
        None,
        false,
    ))
}

#[tokio::test]
async fn create_user_writes_the_account_and_publishes_an_event() {
    let events: Arc<Mutex<Vec<Envelope>>> = Arc::default();
    let sink = events.clone();
    let bus = EventBus::builder()
        .inline("collect", move |envelope| {
            sink.lock().unwrap().push(envelope.clone());
            Ok(())
        })
        .build();
    let t = TestCtx::with_events(bus).await;

    let input = CreateUser {
        name: "Alice".into(),
        email: "Alice@Example.com".into(),
        display_name: Some("  Alice Liddell ".into()),
        is_admin: true,
        password: None,
    };
    let (created, queries) = count_queries(users::create_user(&t.ctx, &Actor::System, input)).await;
    let created = created.unwrap();
    // The account, its primary address (E13.5) and its entry in the security log.
    assert!(queries <= 4, "{queries} queries");

    assert_eq!(created.name, "Alice");
    assert_eq!(created.display_name, "Alice Liddell");
    assert_eq!(created.created_at, T0);
    let private = created.private.as_ref().expect("System sees private fields");
    assert_eq!(private.email, "Alice@Example.com");
    assert!(private.is_admin);
    assert_eq!(private.state, UserState::Active);

    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].actor, ActorRef::System);
    match &events[0].event {
        Event::UserCreated(event) => {
            assert_eq!(event.user, created.id);
            assert_eq!(event.name, "Alice");
        }
        other => panic!("unexpected event {other:?}"),
    }
}

#[tokio::test]
async fn only_administrators_and_system_create_users() {
    let t = TestCtx::new().await;
    let admin = create_as_system(&t, "admin").await.id;
    let plain = create_as_system(&t, "plain").await.id;

    let refused = [
        (Actor::Anonymous, Error::Unauthenticated),
        (user(plain, false), Error::Forbidden),
        // An administrator's token needs `write:admin`.
        (token(admin, true, "write:user,read:admin"), Error::Forbidden),
        // `write:admin` on a token of a user who is not an administrator grants nothing.
        (token(plain, false, "all"), Error::Forbidden),
    ];
    for (actor, error) in refused {
        let result = users::create_user(&t.ctx, &actor, create("x")).await;
        assert_eq!(result, Err(error), "{actor:?}");
    }

    for (i, actor) in [user(admin, true), token(admin, true, "write:admin")]
        .into_iter()
        .enumerate()
    {
        let name = format!("made{i}");
        let made = users::create_user(&t.ctx, &actor, create(&name)).await.unwrap();
        assert_eq!(made.name, name);
    }
}

#[tokio::test]
async fn permission_is_checked_before_validation() {
    let t = TestCtx::new().await;
    let result = users::create_user(&t.ctx, &Actor::Anonymous, CreateUser::default()).await;
    assert_eq!(result, Err(Error::Unauthenticated));
}

#[tokio::test]
async fn invalid_input_reports_every_field() {
    let t = TestCtx::new().await;
    let input = CreateUser {
        name: String::new(),
        email: "no-at-sign".into(),
        display_name: Some("x".repeat(101)),
        is_admin: false,
        password: Some("short".into()),
    };
    let result = users::create_user(&t.ctx, &Actor::System, input).await;
    assert_eq!(
        result,
        Err(Error::Invalid {
            fields: vec![
                FieldError::new("name", codes::REQUIRED),
                FieldError::new("email", codes::INVALID),
                FieldError::new("display_name", codes::TOO_LONG),
                FieldError::new("password", codes::TOO_SHORT),
            ]
        })
    );
}

#[tokio::test]
async fn names_and_emails_are_unique_without_regard_to_case() {
    let events: Arc<Mutex<Vec<Envelope>>> = Arc::default();
    let sink = events.clone();
    let bus = EventBus::builder()
        .inline("collect", move |envelope| {
            sink.lock().unwrap().push(envelope.clone());
            Ok(())
        })
        .build();
    let t = TestCtx::with_events(bus).await;
    create_as_system(&t, "bob").await;

    let same_name = CreateUser {
        name: "BOB".into(),
        email: "other@example.com".into(),
        ..Default::default()
    };
    assert_eq!(
        users::create_user(&t.ctx, &Actor::System, same_name).await,
        Err(Error::conflict(codes::NAME_TAKEN))
    );
    let same_email = CreateUser {
        name: "robert".into(),
        email: "BOB@EXAMPLE.COM".into(),
        ..Default::default()
    };
    assert_eq!(
        users::create_user(&t.ctx, &Actor::System, same_email).await,
        Err(Error::conflict(codes::EMAIL_TAKEN))
    );
    // Only the first creation was announced.
    assert_eq!(events.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn list_users_pages_through_all_users_in_name_order() {
    let t = TestCtx::new().await;
    for name in ["carol", "Alice", "eve", "bob", "dave"] {
        create_as_system(&t, name).await;
    }

    let mut names = Vec::new();
    let mut page = PageRequest::first().with_limit(2);
    let mut pages = 0;
    loop {
        let (result, queries) = count_queries(users::list_users(
            &t.ctx,
            &Actor::Anonymous,
            UserQuery::default(),
            page.clone(),
        ))
        .await;
        let result = result.unwrap();
        assert_eq!(queries, 1);
        assert!(result.items.len() <= 2);
        pages += 1;
        names.extend(result.items.into_iter().map(|u| u.name));
        match result.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(2),
            None => break,
        }
    }
    assert_eq!(names, ["Alice", "bob", "carol", "dave", "eve"]);
    assert_eq!(pages, 3);
}

#[tokio::test]
async fn list_users_filters_by_name_prefix() {
    let t = TestCtx::new().await;
    for name in ["ann", "Anna", "bob", "an_x", "anxa"] {
        create_as_system(&t, name).await;
    }
    let list = |prefix: &str| {
        let query = UserQuery {
            name_prefix: Some(prefix.to_owned()),
        };
        users::list_users(&t.ctx, &Actor::Anonymous, query, PageRequest::first())
    };
    let names = |page: crate::Page<users::UserSummary>| -> Vec<String> {
        page.items.into_iter().map(|u| u.name).collect()
    };
    assert_eq!(names(list("AN").await.unwrap()), ["an_x", "ann", "Anna", "anxa"]);
    // `_` is a literal character, not a wildcard.
    assert_eq!(names(list("an_").await.unwrap()), ["an_x"]);
    assert!(names(list("%").await.unwrap()).is_empty());
}

#[tokio::test]
async fn private_fields_are_shown_to_the_user_and_administrators_only() {
    let t = TestCtx::new().await;
    let admin = create_as_system(&t, "admin").await.id;
    let alice = create_as_system(&t, "alice").await.id;
    let bob = create_as_system(&t, "bob").await.id;

    let visible = async |actor: Actor| -> Vec<UserId> {
        let page = users::list_users(&t.ctx, &actor, UserQuery::default(), PageRequest::first())
            .await
            .unwrap();
        page.items
            .into_iter()
            .filter(|u| u.private.is_some())
            .map(|u| u.id)
            .collect()
    };
    assert_eq!(visible(Actor::Anonymous).await, []);
    assert_eq!(visible(user(alice, false)).await, [alice]);
    assert_eq!(visible(user(admin, true)).await, [admin, alice, bob]);
    assert_eq!(visible(Actor::System).await, [admin, alice, bob]);
    assert_eq!(visible(token(alice, false, "read:user")).await, [alice]);
    // An administrator's token shows others' private fields only with `read:admin`.
    assert_eq!(visible(token(admin, true, "read:user")).await, [admin]);
    assert_eq!(
        visible(token(admin, true, "read:admin")).await,
        [admin, alice, bob]
    );

    let refused = users::list_users(
        &t.ctx,
        &token(alice, false, "write:repository"),
        UserQuery::default(),
        PageRequest::first(),
    )
    .await;
    assert_eq!(refused, Err(Error::Forbidden));
}

#[tokio::test]
async fn a_cursor_of_another_list_is_invalid() {
    let t = TestCtx::new().await;
    let foreign = crate::Cursor::encode("repositories", &"alice");
    let result = users::list_users(
        &t.ctx,
        &Actor::Anonymous,
        UserQuery::default(),
        PageRequest::after(foreign),
    )
    .await;
    assert_eq!(result, Err(Error::invalid("cursor", codes::INVALID)));
}

// ---------------------------------------------------------------------------------------------------
// E04.1: the user model, passwords and signing in.

const PASSWORD: &str = "Tr0ub4dor&3";

async fn create_with_password(t: &TestCtx, name: &str, is_admin: bool) -> User {
    let input = CreateUser {
        is_admin,
        password: Some(PASSWORD.into()),
        ..create(name)
    };
    users::create_user(&t.ctx, &Actor::System, input).await.unwrap()
}

fn credentials(login: &str, password: &str) -> Credentials {
    Credentials {
        login: login.to_owned(),
        password: password.into(),
    }
}

async fn sign_in(t: &TestCtx, login: &str, password: &str) -> Result<users::Authenticated, Error> {
    users::authenticate(&t.ctx, &Actor::Anonymous, credentials(login, password)).await
}

async fn stored_hash(t: &TestCtx, name: &str) -> Option<String> {
    cove_store::users::find_login(t.store.reader(), name)
        .await
        .unwrap()
        .unwrap()
        .password_hash
}

#[tokio::test]
async fn reserved_and_malformed_names_are_refused() {
    let t = TestCtx::new().await;
    for (name, code) in [
        ("api", codes::RESERVED),
        ("Ghost", codes::RESERVED),
        ("alice.keys", codes::RESERVED),
        ("-alice", codes::INVALID),
        ("al..ice", codes::INVALID),
    ] {
        let input = CreateUser {
            email: "someone@example.com".into(),
            ..create(name)
        };
        let result = users::create_user(&t.ctx, &Actor::System, input).await;
        assert_eq!(result, Err(Error::invalid("name", code)), "{name}");
    }
    let common = CreateUser {
        password: Some("iloveyou".into()),
        ..create("alice")
    };
    assert_eq!(
        users::create_user(&t.ctx, &Actor::System, common).await,
        Err(Error::invalid("password", codes::TOO_COMMON))
    );
}

#[tokio::test]
async fn users_sign_in_with_name_or_email() {
    let t = TestCtx::new().await;
    let admin = create_with_password(&t, "Admin1", true).await;
    let alice = create_with_password(&t, "alice", false).await;

    let signed = sign_in(&t, "admin1", PASSWORD).await.unwrap();
    assert_eq!(signed.user.id, admin.id);
    assert_eq!(signed.actor, user(admin.id, true));
    assert!(signed.user.private.is_some());

    let (signed, queries) = count_queries(sign_in(&t, "ALICE@example.com", PASSWORD)).await;
    let signed = signed.unwrap();
    assert_eq!(queries, 1, "one lookup, no write when nothing is rehashed");
    assert_eq!(signed.actor, user(alice.id, false));
    assert_eq!(signed.user.name, "alice");
}

#[tokio::test]
async fn failed_sign_ins_do_not_tell_why() {
    let t = TestCtx::new().await;
    create_with_password(&t, "alice", false).await;
    create_as_system(&t, "nopass").await;

    assert_eq!(
        sign_in(&t, "alice", "wrong-password").await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        sign_in(&t, "mallory", PASSWORD).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(sign_in(&t, "nopass", PASSWORD).await, Err(Error::Unauthenticated));
    assert_eq!(sign_in(&t, "", PASSWORD).await, Err(Error::Unauthenticated));
    assert_eq!(
        sign_in(&t, "alice", &"x".repeat(2000)).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn unknown_users_cost_the_same_hashing_work_as_known_ones() {
    let t = TestCtx::new().await;
    create_with_password(&t, "alice", false).await;
    create_with_password(&t, "carol", false).await;
    create_as_system(&t, "nopass").await;
    users::disable_user(&t.ctx, &Actor::System, "carol".into())
        .await
        .unwrap();
    let passwords = t.ctx.passwords();

    // Each attempt runs exactly one Argon2 verification with the instance's parameters and makes no
    // hash, whatever the outcome: known user with a wrong password, unknown user, user without a
    // password, disabled user.
    for (login, password, outcome) in [
        ("alice", "wrong-password", Err(Error::Unauthenticated)),
        ("mallory", "wrong-password", Err(Error::Unauthenticated)),
        ("nopass", PASSWORD, Err(Error::Unauthenticated)),
        ("carol", PASSWORD, Err(Error::Forbidden)),
        ("alice", PASSWORD, Ok(())),
    ] {
        let before = passwords.work();
        let result = sign_in(&t, login, password).await.map(|_| ());
        let after = passwords.work();
        assert_eq!(result, outcome, "{login}");
        assert_eq!(after.verifications, before.verifications + 1, "{login}");
        assert_eq!(after.last_verified, Some(TEST_PARAMS), "{login}");
        assert_eq!(after.hashes, before.hashes, "{login}");
    }
}

#[tokio::test]
async fn new_parameters_rehash_at_the_next_sign_in() {
    let t = TestCtx::new().await;
    let alice = create_with_password(&t, "alice", false).await;
    let old = stored_hash(&t, "alice").await.unwrap();
    assert!(old.starts_with("$argon2id$v=19$m=64,t=1,p=1$"), "{old}");

    let stronger = PasswordParams {
        memory_kib: 128,
        iterations: 2,
        parallelism: 1,
    };
    users::set_password_params(&t.ctx, &Actor::System, stronger)
        .await
        .unwrap();
    assert_eq!(
        users::password_params(&t.ctx, &Actor::System).await.unwrap(),
        stronger
    );

    t.clock.advance(std::time::Duration::from_secs(60));
    let before = t.ctx.passwords().work();
    sign_in(&t, "alice", PASSWORD).await.unwrap();
    assert_eq!(t.ctx.passwords().work().hashes, before.hashes + 1);
    let new = stored_hash(&t, "alice").await.unwrap();
    assert!(new.starts_with("$argon2id$v=19$m=128,t=2,p=1$"), "{new}");
    // A rehash is not a change of the account.
    let seen = users::get_user(&t.ctx, &Actor::System, alice.id.into())
        .await
        .unwrap();
    assert_eq!(seen.private.unwrap().updated_at, T0);

    // The next sign-in verifies with the new parameters and rehashes nothing.
    let before = t.ctx.passwords().work();
    sign_in(&t, "alice", PASSWORD).await.unwrap();
    let after = t.ctx.passwords().work();
    assert_eq!(after.hashes, before.hashes);
    assert_eq!(after.last_verified, Some(stronger));
    assert_eq!(stored_hash(&t, "alice").await.unwrap(), new);
}

#[tokio::test]
async fn password_parameters_are_managed_by_administrators() {
    let t = TestCtx::new().await;
    let alice = create_as_system(&t, "alice").await.id;
    let params = PasswordParams {
        iterations: 3,
        ..TEST_PARAMS
    };
    assert_eq!(
        users::set_password_params(&t.ctx, &user(alice, false), params).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        users::password_params(&t.ctx, &Actor::Anonymous).await,
        Err(Error::Unauthenticated)
    );
    let invalid = PasswordParams {
        iterations: 0,
        ..TEST_PARAMS
    };
    assert_eq!(
        users::set_password_params(&t.ctx, &Actor::System, invalid).await,
        Err(Error::invalid("iterations", codes::OUT_OF_RANGE))
    );
    assert_eq!(t.ctx.passwords().params(), TEST_PARAMS);
}

#[tokio::test]
async fn get_user_by_id_or_name() {
    let t = TestCtx::new().await;
    let alice = create_as_system(&t, "Alice").await;

    let by_name = users::get_user(&t.ctx, &Actor::Anonymous, "aLiCe".into())
        .await
        .unwrap();
    assert_eq!(by_name.id, alice.id);
    assert_eq!(by_name.private, None);
    let (by_id, queries) =
        count_queries(users::get_user(&t.ctx, &user(alice.id, false), alice.id.into())).await;
    assert_eq!(queries, 1);
    assert_eq!(by_id.unwrap().private.unwrap().email, "Alice@example.com");

    assert_eq!(
        users::get_user(&t.ctx, &Actor::Anonymous, "bob".into()).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        users::get_user(&t.ctx, &Actor::Anonymous, UserId::new(999).into()).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        users::get_user(&t.ctx, &token(alice.id, false, "read:issue"), alice.id.into()).await,
        Err(Error::Forbidden)
    );
}

#[tokio::test]
async fn users_update_their_own_profile() {
    let t = TestCtx::new().await;
    let alice = create_as_system(&t, "alice").await.id;
    let bob = create_as_system(&t, "bob").await.id;
    t.clock.advance(std::time::Duration::from_secs(5));

    let change = UpdateUser {
        display_name: Some(" Alice L. ".into()),
        email: Some("ALICE@new.example".into()),
        ..UpdateUser::of(alice)
    };
    let changed = users::update_user(&t.ctx, &user(alice, false), change)
        .await
        .unwrap();
    assert_eq!(changed.display_name, "Alice L.");
    let private = changed.private.unwrap();
    assert_eq!(private.email, "ALICE@new.example");
    assert!(private.updated_at > T0);

    // Through a token with `write:user`, but not with `read:user` only.
    let rename = |name: &str| UpdateUser {
        display_name: Some(name.into()),
        ..UpdateUser::of(alice)
    };
    users::update_user(&t.ctx, &token(alice, false, "write:user"), rename("A"))
        .await
        .unwrap();
    assert_eq!(
        users::update_user(&t.ctx, &token(alice, false, "read:user"), rename("B")).await,
        Err(Error::Forbidden)
    );

    // Not someone else's, not anonymously, not the administrator flag, not a taken address.
    assert_eq!(
        users::update_user(&t.ctx, &user(bob, false), rename("C")).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        users::update_user(&t.ctx, &Actor::Anonymous, rename("C")).await,
        Err(Error::Unauthenticated)
    );
    let promote = UpdateUser {
        is_admin: Some(true),
        ..UpdateUser::of(alice)
    };
    assert_eq!(
        users::update_user(&t.ctx, &user(alice, false), promote).await,
        Err(Error::Forbidden)
    );
    let taken = UpdateUser {
        email: Some("Bob@Example.com".into()),
        ..UpdateUser::of(alice)
    };
    assert_eq!(
        users::update_user(&t.ctx, &user(alice, false), taken).await,
        Err(Error::conflict(codes::EMAIL_TAKEN))
    );
    let invalid = UpdateUser {
        email: Some("not an address".into()),
        ..UpdateUser::of(alice)
    };
    assert_eq!(
        users::update_user(&t.ctx, &user(alice, false), invalid).await,
        Err(Error::invalid("email", codes::INVALID))
    );
    assert_eq!(
        users::update_user(&t.ctx, &Actor::System, UpdateUser::of("nobody")).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn the_last_active_administrator_stays() {
    let t = TestCtx::new().await;
    let root = create_with_password(&t, "root", true).await.id;
    let demote = |id: UserId| UpdateUser {
        is_admin: Some(false),
        ..UpdateUser::of(id)
    };
    let last_admin = Err(Error::conflict(codes::LAST_ADMIN));

    assert_eq!(
        users::update_user(&t.ctx, &user(root, true), demote(root))
            .await
            .map(|_| ()),
        last_admin
    );
    assert_eq!(
        users::disable_user(&t.ctx, &Actor::System, root.into())
            .await
            .map(|_| ()),
        last_admin
    );

    // With a second administrator both work.
    let other = create_with_password(&t, "other", true).await.id;
    let demoted = users::update_user(&t.ctx, &user(root, true), demote(root))
        .await
        .unwrap();
    assert!(!demoted.private.unwrap().is_admin);
    assert_eq!(
        users::disable_user(&t.ctx, &Actor::System, other.into())
            .await
            .map(|_| ()),
        last_admin
    );
}

#[tokio::test]
async fn disabled_users_cannot_sign_in_until_enabled() {
    let t = TestCtx::new().await;
    let admin = create_with_password(&t, "admin1", true).await.id;
    let alice = create_with_password(&t, "alice", false).await.id;

    assert_eq!(
        users::disable_user(&t.ctx, &user(alice, false), alice.into())
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    let disabled = users::disable_user(&t.ctx, &user(admin, true), alice.into())
        .await
        .unwrap();
    assert_eq!(disabled.private.unwrap().state, UserState::Disabled);
    // Disabling twice changes nothing.
    users::disable_user(&t.ctx, &user(admin, true), "alice".into())
        .await
        .unwrap();
    assert_eq!(sign_in(&t, "alice", PASSWORD).await, Err(Error::Forbidden));
    assert_eq!(
        users::user_actor(&t.ctx, &Actor::System, alice.into()).await,
        Err(Error::Forbidden)
    );

    let enabled = users::enable_user(&t.ctx, &Actor::System, alice.into())
        .await
        .unwrap();
    assert_eq!(enabled.private.unwrap().state, UserState::Active);
    sign_in(&t, "alice", PASSWORD).await.unwrap();
}

#[tokio::test]
async fn passwords_are_changed_with_the_current_one_or_by_administrators() {
    let t = TestCtx::new().await;
    let alice = create_with_password(&t, "alice", false).await.id;
    let bob = create_with_password(&t, "bob", false).await.id;
    let set = |current: Option<&str>, new: &str| SetPassword {
        user: alice.into(),
        current: current.map(Password::from),
        new: new.into(),
    };
    let me = user(alice, false);

    assert_eq!(
        users::set_password(&t.ctx, &me, set(None, "n3w-Passw0rd")).await,
        Err(Error::invalid("current", codes::REQUIRED))
    );
    assert_eq!(
        users::set_password(&t.ctx, &me, set(Some("wrong-password"), "n3w-Passw0rd")).await,
        Err(Error::invalid("current", codes::INCORRECT))
    );
    assert_eq!(
        users::set_password(&t.ctx, &me, set(Some(PASSWORD), "baseball")).await,
        Err(Error::invalid("new", codes::TOO_COMMON))
    );
    assert_eq!(
        users::set_password(&t.ctx, &user(bob, false), set(Some(PASSWORD), "n3w-Passw0rd")).await,
        Err(Error::Forbidden)
    );
    users::set_password(&t.ctx, &me, set(Some(PASSWORD), "n3w-Passw0rd"))
        .await
        .unwrap();
    assert_eq!(sign_in(&t, "alice", PASSWORD).await, Err(Error::Unauthenticated));
    sign_in(&t, "alice", "n3w-Passw0rd").await.unwrap();

    // System and administrators set it without the current one, but administrators change their own
    // with it.
    users::set_password(&t.ctx, &Actor::System, set(None, "th1rd-Passw0rd"))
        .await
        .unwrap();
    sign_in(&t, "alice", "th1rd-Passw0rd").await.unwrap();
    let admin = create_with_password(&t, "root", true).await.id;
    users::set_password(&t.ctx, &user(admin, true), set(None, "f0urth-Passw0rd"))
        .await
        .unwrap();
    sign_in(&t, "alice", "f0urth-Passw0rd").await.unwrap();
    let own = SetPassword {
        user: admin.into(),
        current: None,
        new: "n3w-Passw0rd".into(),
    };
    assert_eq!(
        users::set_password(&t.ctx, &user(admin, true), own).await,
        Err(Error::invalid("current", codes::REQUIRED))
    );
}

#[tokio::test]
async fn only_system_acts_for_other_users() {
    let t = TestCtx::new().await;
    let admin = create_as_system(&t, "admin1").await.id;
    let created = users::create_user(
        &t.ctx,
        &Actor::System,
        CreateUser {
            is_admin: true,
            ..create("root")
        },
    )
    .await
    .unwrap();

    assert_eq!(
        users::user_actor(&t.ctx, &Actor::System, "root".into()).await,
        Ok(user(created.id, true))
    );
    assert_eq!(
        users::user_actor(&t.ctx, &user(created.id, true), admin.into()).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        users::user_actor(&t.ctx, &Actor::Anonymous, admin.into()).await,
        Err(Error::Unauthenticated)
    );
}
