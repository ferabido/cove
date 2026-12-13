//! E03.16: browser sessions, CSRF tokens and the sign-in throttle.

use std::net::IpAddr;
use std::time::Duration;

use super::TestCtx;
use crate::sessions::{self, SESSION_IDLE, SESSION_LIFETIME, SignIn, SignedIn};
use crate::users::{self, CreateUser, Credentials, User, UserRef};
use crate::{Actor, Error};

const PASSWORD: &str = "Tr0ub4dor&3";

async fn user(t: &TestCtx, name: &str, is_admin: bool) -> User {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        is_admin,
        password: Some(PASSWORD.into()),
        ..Default::default()
    };
    users::create_user(&t.ctx, &Actor::System, input).await.unwrap()
}

fn input(login: &str, password: &str) -> SignIn {
    SignIn::new(
        Credentials {
            login: login.to_owned(),
            password: password.into(),
        },
        Some("192.0.2.1".parse::<IpAddr>().unwrap()),
    )
}

async fn sign_in(t: &TestCtx, login: &str) -> SignedIn {
    sessions::sign_in(&t.ctx, &Actor::Anonymous, input(login, PASSWORD))
        .await
        .unwrap()
}

#[tokio::test]
async fn sign_in_creates_a_session_that_resolves_to_the_user() {
    let t = TestCtx::new().await;
    let alice = user(&t, "alice", false).await;
    let signed = sign_in(&t, "Alice").await;
    assert_eq!(signed.user.id, alice.id);
    assert_eq!(signed.secret.expose().len(), 43);
    assert_eq!(format!("{:?}", signed.secret), "SessionSecret(***)");

    let active = sessions::authenticate_session(&t.ctx, signed.secret.expose())
        .await
        .unwrap();
    assert_eq!(active.session.id, signed.session.id);
    assert_eq!(active.actor.user_id(), Some(alice.id));
    assert_eq!(active.actor, signed.actor);

    // Only the hash is stored.
    let stored = cove_store::sessions::find_by_hash(t.store.reader(), signed.secret.expose())
        .await
        .unwrap();
    assert!(stored.is_none());
}

#[tokio::test]
async fn the_session_value_changes_on_sign_in_and_the_previous_one_ends() {
    let t = TestCtx::new().await;
    user(&t, "alice", false).await;
    let first = sign_in(&t, "alice").await;
    // Signing in again from the same browser (fixation: the browser presents a value it was given).
    let second = sessions::sign_in(
        &t.ctx,
        &first.actor,
        input("alice", PASSWORD).previous(Some(first.secret.expose().to_owned())),
    )
    .await
    .unwrap();
    assert_ne!(first.secret, second.secret);
    assert_ne!(first.session.id, second.session.id);
    assert_eq!(
        sessions::authenticate_session(&t.ctx, first.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
    assert!(
        sessions::authenticate_session(&t.ctx, second.secret.expose())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn wrong_unknown_and_malformed_values_are_unauthenticated() {
    let t = TestCtx::new().await;
    user(&t, "alice", false).await;
    assert_eq!(
        sessions::sign_in(&t.ctx, &Actor::Anonymous, input("alice", "wrong")).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        sessions::sign_in(&t.ctx, &Actor::Anonymous, input("nobody", PASSWORD)).await,
        Err(Error::Unauthenticated)
    );
    for value in ["", "short", &"A".repeat(43), &"!".repeat(43)] {
        assert_eq!(
            sessions::authenticate_session(&t.ctx, value).await,
            Err(Error::Unauthenticated),
            "{value:?}"
        );
    }
}

#[tokio::test]
async fn sessions_expire_when_idle_and_after_their_lifetime() {
    let t = TestCtx::new().await;
    user(&t, "alice", false).await;

    // Idle.
    let signed = sign_in(&t, "alice").await;
    t.clock.advance(SESSION_IDLE - Duration::from_secs(60));
    assert!(
        sessions::authenticate_session(&t.ctx, signed.secret.expose())
            .await
            .is_ok()
    );
    // The use was recorded, so the idle time starts again.
    t.clock.advance(SESSION_IDLE - Duration::from_secs(60));
    assert!(
        sessions::authenticate_session(&t.ctx, signed.secret.expose())
            .await
            .is_ok()
    );
    t.clock.advance(SESSION_IDLE);
    assert_eq!(
        sessions::authenticate_session(&t.ctx, signed.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
    // The ended session was deleted.
    assert_eq!(
        cove_store::sessions::get(t.store.reader(), signed.session.id)
            .await
            .unwrap(),
        None
    );

    // Absolute lifetime, even when used every day.
    let signed = sign_in(&t, "alice").await;
    let mut used = Duration::ZERO;
    while used + Duration::from_secs(86_400) < SESSION_LIFETIME {
        t.clock.advance(Duration::from_secs(86_400));
        used += Duration::from_secs(86_400);
        assert!(
            sessions::authenticate_session(&t.ctx, signed.secret.expose())
                .await
                .is_ok()
        );
    }
    t.clock.advance(SESSION_LIFETIME - used);
    assert_eq!(
        sessions::authenticate_session(&t.ctx, signed.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn sign_out_and_revocation_end_sessions() {
    let t = TestCtx::new().await;
    let alice = user(&t, "alice", false).await;
    let bob = user(&t, "bob", false).await;
    let admin = user(&t, "root", true).await;

    let one = sign_in(&t, "alice").await;
    sessions::sign_out(&t.ctx, one.secret.expose()).await.unwrap();
    assert!(
        sessions::authenticate_session(&t.ctx, one.secret.expose())
            .await
            .is_err()
    );
    // Signing out twice or with garbage is fine.
    sessions::sign_out(&t.ctx, one.secret.expose()).await.unwrap();
    sessions::sign_out(&t.ctx, "garbage").await.unwrap();

    // One session: the owner may, another user learns "not found".
    let a = sign_in(&t, "alice").await;
    let b = sign_in(&t, "bob").await;
    assert_eq!(
        sessions::revoke_session(&t.ctx, &b.actor, a.session.id).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        sessions::revoke_session(&t.ctx, &Actor::Anonymous, a.session.id).await,
        Err(Error::Unauthenticated)
    );
    sessions::revoke_session(&t.ctx, &a.actor, a.session.id)
        .await
        .unwrap();
    assert!(
        sessions::authenticate_session(&t.ctx, a.secret.expose())
            .await
            .is_err()
    );

    // All of a user's sessions: the user or an administrator.
    let a1 = sign_in(&t, "alice").await;
    let a2 = sign_in(&t, "alice").await;
    assert_eq!(
        sessions::revoke_sessions(&t.ctx, &b.actor, UserRef::Id(alice.id)).await,
        Err(Error::Forbidden)
    );
    let root = sign_in(&t, "root").await;
    assert_eq!(root.user.id, admin.id);
    assert_eq!(
        sessions::revoke_sessions(&t.ctx, &root.actor, UserRef::Id(alice.id)).await,
        Ok(2)
    );
    for s in [&a1, &a2] {
        assert!(
            sessions::authenticate_session(&t.ctx, s.secret.expose())
                .await
                .is_err()
        );
    }
    // Bob's session is untouched.
    let active = sessions::authenticate_session(&t.ctx, b.secret.expose())
        .await
        .unwrap();
    assert_eq!(active.session.user, bob.id);
}

#[tokio::test]
async fn a_disabled_user_loses_the_sessions_and_a_new_role_applies_at_once() {
    let t = TestCtx::new().await;
    user(&t, "root", true).await;
    user(&t, "alice", false).await;
    let before = sign_in(&t, "alice").await;
    let mut input = users::UpdateUser::of(UserRef::Name("alice".into()));
    input.is_admin = Some(true);
    users::update_user(&t.ctx, &Actor::System, input).await.unwrap();
    // The change of privileges ends the sessions (E04.10); the next sign-in has the new role.
    assert_eq!(
        sessions::authenticate_session(&t.ctx, before.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
    let signed = sign_in(&t, "alice").await;
    let active = sessions::authenticate_session(&t.ctx, signed.secret.expose())
        .await
        .unwrap();
    assert!(matches!(&active.actor, Actor::User(u) if u.is_admin()));
    let mut input = users::UpdateUser::of(UserRef::Name("alice".into()));
    input.is_admin = Some(false);
    users::update_user(&t.ctx, &Actor::System, input).await.unwrap();
    let signed = sign_in(&t, "alice").await;
    let active = sessions::authenticate_session(&t.ctx, signed.secret.expose())
        .await
        .unwrap();
    assert!(matches!(&active.actor, Actor::User(u) if !u.is_admin()));

    users::disable_user(&t.ctx, &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap();
    assert_eq!(
        sessions::authenticate_session(&t.ctx, signed.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn failed_sign_ins_are_throttled() {
    let t = TestCtx::new().await;
    user(&t, "alice", false).await;
    for _ in 0..sessions::throttle::ACCOUNT_FREE {
        assert_eq!(
            sessions::sign_in(&t.ctx, &Actor::Anonymous, input("alice", "wrong")).await,
            Err(Error::Unauthenticated)
        );
    }
    // The next failure blocks the account, even for the right password.
    assert_eq!(
        sessions::sign_in(&t.ctx, &Actor::Anonymous, input("alice", "wrong")).await,
        Err(Error::Unauthenticated)
    );
    let blocked = sessions::sign_in(&t.ctx, &Actor::Anonymous, input("ALICE", PASSWORD)).await;
    assert_eq!(
        blocked,
        Err(Error::RateLimited {
            retry_after: sessions::throttle::BASE_DELAY
        })
    );
    // Unknown accounts are throttled the same way.
    for _ in 0..=sessions::throttle::ACCOUNT_FREE {
        let _ = sessions::sign_in(&t.ctx, &Actor::Anonymous, input("ghost", "x")).await;
    }
    assert!(matches!(
        sessions::sign_in(&t.ctx, &Actor::Anonymous, input("ghost", "x")).await,
        Err(Error::RateLimited { .. })
    ));
    // After the block the right password works and the count starts over.
    t.clock.advance(sessions::throttle::BASE_DELAY);
    sign_in(&t, "alice").await;
    assert_eq!(
        sessions::sign_in(&t.ctx, &Actor::Anonymous, input("alice", "wrong")).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn purge_removes_ended_sessions_for_system_only() {
    let t = TestCtx::new().await;
    user(&t, "alice", false).await;
    let signed = sign_in(&t, "alice").await;
    assert_eq!(
        sessions::purge_ended_sessions(&t.ctx, &signed.actor).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        sessions::purge_ended_sessions(&t.ctx, &Actor::System).await,
        Ok(0)
    );
    t.clock.advance(SESSION_IDLE);
    assert_eq!(
        sessions::purge_ended_sessions(&t.ctx, &Actor::System).await,
        Ok(1)
    );
}

#[test]
fn csrf_tokens_are_bound_to_their_session_or_seed() {
    let seed = sessions::new_csrf_seed().unwrap();
    let other = sessions::new_csrf_seed().unwrap();
    assert_ne!(seed, other);
    assert_eq!(format!("{seed:?}"), "CsrfSeed(***)");
    let token = sessions::csrf_token(seed.expose()).unwrap();
    assert_ne!(token, seed.expose());
    assert!(sessions::csrf_valid(seed.expose(), &token));
    assert!(!sessions::csrf_valid(other.expose(), &token));
    assert!(!sessions::csrf_valid(seed.expose(), ""));
    assert!(!sessions::csrf_valid(seed.expose(), &token[1..]));
    assert_eq!(sessions::csrf_token("not a seed"), None);
    assert!(!sessions::csrf_valid("", ""));
}

// ---------------------------------------------------------------------------------------------------
// Devices and rotation (E04.10)

const FIREFOX_LINUX: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:130.0) Gecko/20100101 Firefox/130.0";
const SAFARI_IOS: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 \
    (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";

#[test]
fn user_agents_are_summarised_to_browser_and_system() {
    use crate::sessions::summarize_user_agent as summary;
    assert_eq!(summary(FIREFOX_LINUX), "Firefox, Linux");
    assert_eq!(summary(SAFARI_IOS), "Safari, iOS");
    assert_eq!(
        summary(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36 Edg/130.0"
        ),
        "Edge, Windows"
    );
    assert_eq!(
        summary("Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 Chrome/130.0 Mobile Safari/537.36"),
        "Chrome, Android"
    );
    assert_eq!(summary("something-else/1.0"), "");
    assert_eq!(summary(""), "");
    // Bounded, and never splits a character.
    assert_eq!(summary(&"\u{e9}".repeat(1000)), "");
}

#[tokio::test]
async fn sessions_list_with_device_and_address_and_mark_new_devices() {
    use std::sync::{Arc, Mutex};

    use crate::events::{Envelope, Event};
    use crate::{EventBus, UserId};

    let events: Arc<Mutex<Vec<Envelope>>> = Arc::default();
    let sink = events.clone();
    let bus = EventBus::builder()
        .inline("collect", move |envelope| {
            sink.lock().unwrap().push(envelope.clone());
            Ok(())
        })
        .build();
    let t = TestCtx::with_events(bus).await;
    let alice = user(&t, "alice", false).await;
    let _: UserId = alice.id;

    let first = sessions::sign_in(
        &t.ctx,
        &Actor::Anonymous,
        input("alice", PASSWORD).user_agent(Some(FIREFOX_LINUX)),
    )
    .await
    .unwrap();
    assert_eq!(first.session.device, "Firefox, Linux");
    assert_eq!(first.session.address.as_deref(), Some("192.0.2.1"));
    // The same device again: no second event.
    sessions::sign_in(
        &t.ctx,
        &Actor::Anonymous,
        input("alice", PASSWORD).user_agent(Some(FIREFOX_LINUX)),
    )
    .await
    .unwrap();
    let phone = sessions::sign_in(
        &t.ctx,
        &Actor::Anonymous,
        input("alice", PASSWORD).user_agent(Some(SAFARI_IOS)),
    )
    .await
    .unwrap();

    let new_devices: Vec<String> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|envelope| match &envelope.event {
            Event::NewDeviceSignIn(event) => {
                assert_eq!(event.user, alice.id);
                Some(event.device.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(new_devices, ["Firefox, Linux", "Safari, iOS"]);

    let listed = sessions::list_sessions(&t.ctx, &first.actor, None).await.unwrap();
    assert_eq!(listed.len(), 3);
    assert!(!listed[0].device.is_empty());
    assert!(
        listed
            .iter()
            .any(|s| s.id == phone.session.id && s.device == "Safari, iOS")
    );

    // Someone else does not see them; an administrator does.
    user(&t, "bob", false).await;
    let bob = sign_in(&t, "bob").await;
    assert_eq!(
        sessions::list_sessions(&t.ctx, &bob.actor, Some(UserRef::Name("alice".into()))).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        sessions::list_sessions(&t.ctx, &Actor::System, Some(UserRef::Name("alice".into())))
            .await
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        sessions::revoke_session(&t.ctx, &bob.actor, first.session.id).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn the_last_use_is_recorded_at_most_once_a_minute() {
    let t = TestCtx::new().await;
    user(&t, "alice", false).await;
    let signed = sign_in(&t, "alice").await;
    t.clock.advance(Duration::from_secs(30));
    let (active, queries) =
        cove_store::count_queries(sessions::authenticate_session(&t.ctx, signed.secret.expose())).await;
    assert_eq!(active.unwrap().session.last_seen_at, signed.session.last_seen_at);
    assert_eq!(queries, 1, "no write inside the minute");
    t.clock.advance(Duration::from_secs(40));
    let active = sessions::authenticate_session(&t.ctx, signed.secret.expose())
        .await
        .unwrap();
    assert!(active.session.last_seen_at > signed.session.last_seen_at);
}

#[tokio::test]
async fn a_revoked_session_is_refused_and_others_can_be_revoked_at_once() {
    let t = TestCtx::new().await;
    user(&t, "alice", false).await;
    let one = sign_in(&t, "alice").await;
    let two = sign_in(&t, "alice").await;
    let three = sign_in(&t, "alice").await;

    sessions::revoke_session(&t.ctx, &one.actor, two.session.id)
        .await
        .unwrap();
    assert_eq!(
        sessions::authenticate_session(&t.ctx, two.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
    let ended = sessions::revoke_sessions_except(
        &t.ctx,
        &one.actor,
        UserRef::Name("alice".into()),
        Some(one.session.id),
    )
    .await
    .unwrap();
    assert_eq!(ended, 1);
    assert_eq!(
        sessions::authenticate_session(&t.ctx, three.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
    assert!(
        sessions::authenticate_session(&t.ctx, one.secret.expose())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn rotation_ends_other_sessions_and_gives_the_kept_one_a_new_value() {
    let t = TestCtx::new().await;
    user(&t, "alice", false).await;
    let keep = sign_in(&t, "alice").await;
    let other = sign_in(&t, "alice").await;

    let rotated = sessions::rotate_sessions_of(
        &t.ctx,
        &keep.actor,
        UserRef::Name("alice".into()),
        Some(keep.session.id),
    )
    .await
    .unwrap();
    assert_eq!(rotated.ended, 1);
    let fresh = rotated.secret.expect("the kept session has a new value");
    assert_ne!(fresh, keep.secret);
    assert_eq!(
        sessions::authenticate_session(&t.ctx, keep.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        sessions::authenticate_session(&t.ctx, other.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
    let active = sessions::authenticate_session(&t.ctx, fresh.expose())
        .await
        .unwrap();
    assert_eq!(active.session.id, keep.session.id);
}

#[tokio::test]
async fn a_password_change_rotates_the_sessions_of_the_user() {
    let t = TestCtx::new().await;
    let alice = user(&t, "alice", false).await;
    let here = sign_in(&t, "alice").await;
    let elsewhere = sign_in(&t, "alice").await;
    let bob = user(&t, "bob", false).await;
    let bobs = sign_in(&t, "bob").await;
    let _ = bob;

    let rotated = users::set_password_keeping(
        &t.ctx,
        &here.actor,
        users::SetPassword {
            user: alice.id.into(),
            current: Some(PASSWORD.into()),
            new: "a different long passphrase".into(),
        },
        here.session.id,
    )
    .await
    .unwrap();
    assert_eq!(rotated.ended, 1);
    let fresh = rotated.secret.unwrap();
    assert!(
        sessions::authenticate_session(&t.ctx, fresh.expose())
            .await
            .is_ok()
    );
    assert_eq!(
        sessions::authenticate_session(&t.ctx, here.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        sessions::authenticate_session(&t.ctx, elsewhere.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
    // Other users are not touched.
    assert!(
        sessions::authenticate_session(&t.ctx, bobs.secret.expose())
            .await
            .is_ok()
    );

    // The plain function ends every session of the user.
    users::set_password(
        &t.ctx,
        &Actor::System,
        users::SetPassword {
            user: alice.id.into(),
            current: None,
            new: "yet another long passphrase".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        sessions::authenticate_session(&t.ctx, fresh.expose()).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn changing_the_administrator_flag_ends_the_sessions_of_that_user() {
    let t = TestCtx::new().await;
    user(&t, "root", true).await;
    let alice = user(&t, "alice", false).await;
    let session = sign_in(&t, "alice").await;
    let root = sign_in(&t, "root").await;

    users::update_user(
        &t.ctx,
        &root.actor,
        users::UpdateUser {
            display_name: Some("Alice".into()),
            ..users::UpdateUser::of(alice.id)
        },
    )
    .await
    .unwrap();
    assert!(
        sessions::authenticate_session(&t.ctx, session.secret.expose())
            .await
            .is_ok()
    );

    users::update_user(
        &t.ctx,
        &root.actor,
        users::UpdateUser {
            is_admin: Some(true),
            ..users::UpdateUser::of(alice.id)
        },
    )
    .await
    .unwrap();
    assert_eq!(
        sessions::authenticate_session(&t.ctx, session.secret.expose()).await,
        Err(Error::Unauthenticated)
    );
    assert!(
        sessions::authenticate_session(&t.ctx, root.secret.expose())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_user_keeps_a_bounded_number_of_sessions() {
    let t = TestCtx::new().await;
    let alice = user(&t, "alice", false).await;
    for _ in 0..sessions::MAX_SESSIONS_PER_USER + 5 {
        t.clock.advance(Duration::from_secs(1));
        sign_in(&t, "alice").await;
    }
    let listed = sessions::list_sessions(&t.ctx, &Actor::System, Some(alice.id.into()))
        .await
        .unwrap();
    assert_eq!(listed.len(), sessions::MAX_SESSIONS_PER_USER as usize);
}
