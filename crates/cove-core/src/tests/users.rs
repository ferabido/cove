//! The users domain: the sample command and query of the conventions (E03.1).

use std::sync::{Arc, Mutex};

use cove_store::count_queries;

use super::{T0, TestCtx};
use crate::events::{Envelope, Event, EventBus};
use crate::users::{self, CreateUser, User, UserQuery, UserState};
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
    };
    let (created, queries) = count_queries(users::create_user(&t.ctx, &Actor::System, input)).await;
    let created = created.unwrap();
    assert!(queries <= 2, "{queries} queries");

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
    };
    let result = users::create_user(&t.ctx, &Actor::System, input).await;
    assert_eq!(
        result,
        Err(Error::Invalid {
            fields: vec![
                FieldError::new("name", codes::REQUIRED),
                FieldError::new("email", codes::INVALID),
                FieldError::new("display_name", codes::TOO_LONG),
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
