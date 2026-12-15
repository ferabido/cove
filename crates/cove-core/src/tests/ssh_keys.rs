//! The SSH key domain (E06.8): parsing and validation, uniqueness over the instance, permissions, the
//! lookup of the SSH server and last use, events and the security log. Fingerprints are checked against
//! the output of `ssh-keygen -lf` for keys generated with it (the keys below).

use std::time::Duration;

use base64ct::{Base64, Encoding};

use super::TestCtx;
use crate::security_log::{self, SecurityLogQuery};
use crate::ssh_keys::{self, AddSshKey, SshKeyInfo, SshKeyQuery};
use crate::users::{self, CreateUser};
use crate::{Access, Actor, Error, PageRequest, Scope, ScopeCategory, Scopes, SshKeyId, UserId, codes};

pub(super) const ED25519: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKu1k9GrmGOYxe1+IrSbhxxdx29GjOQ9Z9Ep5VxXEUBW k_ed25519_256@test";
pub(super) const ED25519_FP: &str = "SHA256:Wln6WrajiGElUI/jtyNqEeGEMbne0h9+rcfPsc+nXes";
pub(super) const P256: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBMCkGOixubZSFJiTPkOwE/O4Ls7v9FJU/OjgjNLWgz7Nm7nSffRKTubO254mJvqlROzH3BsJwS1ecZpwexHQU94= k_ecdsa_256@test";
pub(super) const P256_FP: &str = "SHA256:SsStlTLpzAdWGAb7yYOIUZIB7UT4SJXWM6Ab7JbWLv0";
pub(super) const P384: &str = "ecdsa-sha2-nistp384 AAAAE2VjZHNhLXNoYTItbmlzdHAzODQAAAAIbmlzdHAzODQAAABhBDdWzl0P0Qnxu1/p6BbkMYlCq0DewyQnIZLxoWuSG0RNWPj51xhMLSvaMwcAiR1Ne/rnw28SY4U5f7FhgHfqcEdHokHrTJUko49vR35oidG+d4S+wK+QyMi9nI2pavxYrA== k_ecdsa_384@test";
pub(super) const P384_FP: &str = "SHA256:Mfhs1Hi76tpenuqv1eo/JhCv0AZixBY2QLp/LN3+l2I";
pub(super) const P521: &str = "ecdsa-sha2-nistp521 AAAAE2VjZHNhLXNoYTItbmlzdHA1MjEAAAAIbmlzdHA1MjEAAACFBAGR9Ks/fV/vhNAIpGaiz6SqE8+4mt62zrFxgfFqZEMxU0FkveeqNGqcxbZmnUY3wPr1291JAt8/OhBcnT2FClQvPAGuXnJtq58zpxvNoExmHIMt5XDDku1cKEI2RKnXgOo6eYQierGJtXw5SeENiWkurnvo17E4LNtmwukt1l8SbPE8OA== k_ecdsa_521@test";
const P521_FP: &str = "SHA256:92UFx3i+X3rcvgEoK8ynZDMZjH2VM7YTK/YsAjI5XpU";
pub(super) const RSA2048: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCzm6725bZ9EnqfpGSBTEXpzE73/LJ9euHIKb0YOh0dagQrIALU7i2CnppAWkbMAC+BDEEqITlZjNloKGEqmpwu8qOXuzIZBY25zBmWyHnHaB18w/pVBT3vlksMZpuy1FAVKDnUz1HwCiJTuU+GQD7gdHAZ42F4leDqwSNJBiq3imasXLuRqvCjhidl+CweQC1LarDZZk0J+mOD1Q3o0J31UcmCFtzDGlJNRBUMHwy/FZbyxEElB1l3ZAQrsOVAXtIBzr80XCZQH6D2NBlbi7XlIeEPVOmtTTAjxtpCntUzH68+E6Yl2rz5MRzi2TijOTf0lm89xokZ43ouStjjT4rj k_rsa_2048@test";
pub(super) const RSA3072: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABgQC47MtIm7TJKR7DF1MPQpUuME5RIE8umkciFNhu2BXKjoBFfZ8/qetsxcnWsn+/rTnUYY/T10GHjPqAnQQveCC3IZXwRKVXH+KWRII0xIVRY4Mah8QoDk8Z1QwTj9/OQwqZqXNAI8aMTQ9Jb6gcGfXYo7gSpEK8pBR8kOlCv45znnYqZ7A3z5/g+sztROadssikVR2ezKuiPg3rbV06lI2majkc1zwCXFmcblYorGKOcQmuvsEvTquGOhtVygIJgrSyIca6MNb+yxT/bqJy4qewp4WhE9Qwmu2PUATpSVIXjUssW3vPy3pLoaU5TzlhWD8b2jYqtTvzHBEoEJQP3tk15Jv9sqA+QBoAM9no4sqG//Jp+oOVCWg7sfB0RVSon1YXFCYvnfPfjWVRPVxqbWtmbW0XX6rwImiFMTG96C5rMlspLP8eh84jScsn+jbpSMKV8KOkIxs4/6jYK5mFteC59jFTwnhWXZLGQo9EAGgwjTT4QiXNh+VkZNVNmUPOkcM= k_rsa_3072@test";
pub(super) const RSA3072_FP: &str = "SHA256:p4sgCBB4g50Gr74Mza1FrpB+wkfzNhOjzOi32GNtKHA";

fn wire(type_name: &str, parts: &[&[u8]]) -> String {
    let mut blob = Vec::new();
    for part in std::iter::once(type_name.as_bytes()).chain(parts.iter().copied()) {
        blob.extend_from_slice(&u32::try_from(part.len()).unwrap().to_be_bytes());
        blob.extend_from_slice(part);
    }
    format!("{type_name} {}", Base64::encode_string(&blob))
}

/// Security keys cannot be generated without a device: build them in the wire format.
fn sk_ed25519() -> String {
    format!(
        "{} yubikey",
        wire("sk-ssh-ed25519@openssh.com", &[&[5u8; 32], b"ssh:"])
    )
}

fn sk_ecdsa() -> String {
    let mut point = vec![4u8];
    point.extend([6u8; 64]);
    format!(
        "{} fido",
        wire(
            "sk-ecdsa-sha2-nistp256@openssh.com",
            &[b"nistp256", &point, b"ssh:"]
        )
    )
}

fn blob_of(line: &str) -> Vec<u8> {
    Base64::decode_vec(line.split(' ').nth(1).unwrap()).unwrap()
}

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

async fn used(t: &TestCtx, id: SshKeyId) -> Option<crate::Timestamp> {
    ssh_keys::get_key(&t.ctx, &Actor::System, id)
        .await
        .unwrap()
        .last_used_at
}

async fn token_for(t: &TestCtx, user: UserId, scope: Scope) -> Actor {
    let created = crate::tokens::create_token(
        &t.ctx,
        &Actor::System,
        crate::tokens::CreateToken {
            user: Some(user.into()),
            name: format!("t{scope}"),
            scopes: std::iter::once(scope).collect::<Scopes>(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    crate::tokens::authenticate_token(&t.ctx, created.secret.expose())
        .await
        .unwrap()
}

async fn actor_of(t: &TestCtx, user: UserId) -> Actor {
    users::user_actor(&t.ctx, &Actor::System, user.into())
        .await
        .unwrap()
}

fn add(key: &str) -> AddSshKey {
    AddSshKey {
        key: key.to_owned(),
        ..Default::default()
    }
}

async fn add_as(t: &TestCtx, actor: &Actor, key: &str) -> Result<SshKeyInfo, Error> {
    ssh_keys::add_key(&t.ctx, actor, add(key)).await
}

fn invalid(field: &'static str, code: &str) -> Error {
    Error::invalid(
        field,
        match code {
            "invalid" => codes::INVALID,
            "weak" => codes::WEAK_KEY,
            "unsupported" => codes::UNSUPPORTED_KEY_TYPE,
            "required" => codes::REQUIRED,
            _ => panic!("{code}"),
        },
    )
}

#[tokio::test]
async fn keys_of_every_accepted_type_are_added_with_the_fingerprint_openssh_prints() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let actor = actor_of(&t, alice).await;

    for (line, fingerprint, key_type, bits, title) in [
        (ED25519, ED25519_FP, "ssh-ed25519", 256, "k_ed25519_256@test"),
        (P256, P256_FP, "ecdsa-sha2-nistp256", 256, "k_ecdsa_256@test"),
        (P384, P384_FP, "ecdsa-sha2-nistp384", 384, "k_ecdsa_384@test"),
        (P521, P521_FP, "ecdsa-sha2-nistp521", 521, "k_ecdsa_521@test"),
        (RSA3072, RSA3072_FP, "ssh-rsa", 3072, "k_rsa_3072@test"),
    ] {
        let key = add_as(&t, &actor, line).await.unwrap();
        assert_eq!(key.fingerprint, fingerprint, "{key_type}");
        assert_eq!(key.key_type, key_type);
        assert_eq!(key.bits, bits);
        // The comment is the default title and is not part of the stored key.
        assert_eq!(key.title, title);
        assert_eq!(key.public_key, line.rsplit_once(' ').unwrap().0);
        assert_eq!(key.user, alice);
        assert_eq!(key.created_at, super::T0);
        assert_eq!(key.last_used_at, None);
    }
    let sk = add_as(&t, &actor, &sk_ed25519()).await.unwrap();
    assert_eq!(
        (sk.key_type.as_str(), sk.bits, sk.title.as_str()),
        ("sk-ssh-ed25519@openssh.com", 256, "yubikey")
    );
    let sk = add_as(&t, &actor, &sk_ecdsa()).await.unwrap();
    assert_eq!(sk.key_type, "sk-ecdsa-sha2-nistp256@openssh.com");
    assert!(sk.fingerprint.starts_with("SHA256:") && sk.fingerprint.len() == 7 + 43);

    // An explicit title wins; without comment and title the type names the key.
    let mut other = add(&ED25519
        .replace("k_ed25519_256@test", "")
        .replace("AAAAIKu1", "AAAAIKu2"));
    other.title = Some("  work laptop ".into());
    assert_eq!(
        ssh_keys::add_key(&t.ctx, &actor, other).await.unwrap().title,
        "work laptop"
    );
    let bare = wire("ssh-ed25519", &[&[9u8; 32]]);
    assert_eq!(add_as(&t, &actor, &bare).await.unwrap().title, "ssh-ed25519");
    // A trailing newline, as in a pasted file, is fine.
    let pasted = format!("{}\n", wire("ssh-ed25519", &[&[10u8; 32]]));
    add_as(&t, &actor, &pasted).await.unwrap();
}

#[tokio::test]
async fn weak_unsupported_and_malformed_keys_are_refused_by_their_code() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let actor = actor_of(&t, alice).await;

    let dsa = wire("ssh-dss", &[&[1u8; 20], &[2u8; 20], &[3u8; 20], &[4u8; 20]]);
    let cert = wire("ssh-ed25519-cert-v01@openssh.com", &[&[1u8; 32]]);
    let damaged = ED25519.replace("AAAAIKu1k9", "AAAAIKu1k");
    for (key, expected) in [
        (RSA2048, invalid("key", "weak")),
        (dsa.as_str(), invalid("key", "weak")),
        (cert.as_str(), invalid("key", "unsupported")),
        ("ssh-ed25519", invalid("key", "invalid")),
        ("hello world", invalid("key", "invalid")),
        (damaged.as_str(), invalid("key", "invalid")),
        ("   ", invalid("key", "required")),
    ] {
        assert_eq!(add_as(&t, &actor, key).await.unwrap_err(), expected, "{key}");
    }
    // A title that is too long or has control characters is refused together with a bad key.
    let mut input = add(RSA2048);
    input.title = Some("x".repeat(101));
    let Error::Invalid { fields } = ssh_keys::add_key(&t.ctx, &actor, input).await.unwrap_err() else {
        panic!("invalid expected")
    };
    assert_eq!(fields.len(), 2);
    let mut input = add(ED25519);
    input.title = Some("a\nb".into());
    assert_eq!(
        ssh_keys::add_key(&t.ctx, &actor, input).await.unwrap_err(),
        Error::invalid("title", codes::INVALID)
    );
    // Nothing was stored.
    let listed = ssh_keys::list_keys(&t.ctx, &actor, SshKeyQuery::default(), PageRequest::first())
        .await
        .unwrap();
    assert!(listed.items.is_empty());
}

#[tokio::test]
async fn a_key_exists_once_on_the_instance() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let bob = make_user(&t, "bob", false).await;
    let alice_actor = actor_of(&t, alice).await;
    let bob_actor = actor_of(&t, bob).await;

    let key = add_as(&t, &alice_actor, ED25519).await.unwrap();
    // The same key for the same user, for another user and under another comment.
    let renamed = ED25519.replace("k_ed25519_256@test", "other");
    for (actor, line) in [
        (&alice_actor, ED25519),
        (&bob_actor, ED25519),
        (&bob_actor, renamed.as_str()),
    ] {
        assert_eq!(
            add_as(&t, actor, line).await.unwrap_err(),
            Error::conflict(codes::KEY_TAKEN)
        );
    }
    // After deleting it, bob may use it.
    ssh_keys::delete_key(&t.ctx, &alice_actor, key.id).await.unwrap();
    assert_eq!(add_as(&t, &bob_actor, ED25519).await.unwrap().user, bob);
}

#[tokio::test]
async fn keys_are_listed_in_pages_and_fetched_one_by_one() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let actor = actor_of(&t, alice).await;
    let mut ids = Vec::new();
    for line in [ED25519, P256, P384, RSA3072] {
        ids.push(add_as(&t, &actor, line).await.unwrap().id);
    }
    let first = ssh_keys::list_keys(
        &t.ctx,
        &actor,
        SshKeyQuery::default(),
        PageRequest::first().with_limit(3),
    )
    .await
    .unwrap();
    assert_eq!(first.items.iter().map(|k| k.id).collect::<Vec<_>>(), ids[..3]);
    let second = ssh_keys::list_keys(
        &t.ctx,
        &actor,
        SshKeyQuery::default(),
        PageRequest::after(first.next_cursor.unwrap()).with_limit(3),
    )
    .await
    .unwrap();
    assert_eq!(second.items.iter().map(|k| k.id).collect::<Vec<_>>(), ids[3..]);
    assert!(second.next_cursor.is_none());

    let one = ssh_keys::get_key(&t.ctx, &actor, ids[1]).await.unwrap();
    assert_eq!(one.fingerprint, P256_FP);
    assert_eq!(
        ssh_keys::get_key(&t.ctx, &actor, SshKeyId::new(9999))
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn users_manage_their_own_keys_and_administrators_any() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let bob = make_user(&t, "bob", false).await;
    let root = make_user(&t, "root", true).await;
    let alice_actor = actor_of(&t, alice).await;
    let bob_actor = actor_of(&t, bob).await;
    let root_actor = actor_of(&t, root).await;
    let key = add_as(&t, &alice_actor, ED25519).await.unwrap();
    let alice_ref = Some(users::UserRef::Id(alice));

    // Anonymous.
    assert_eq!(
        add_as(&t, &Actor::Anonymous, P256).await.unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        ssh_keys::get_key(&t.ctx, &Actor::Anonymous, key.id)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    // Another user: not found for a key, forbidden for naming the user.
    assert_eq!(
        ssh_keys::get_key(&t.ctx, &bob_actor, key.id).await.unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        ssh_keys::delete_key(&t.ctx, &bob_actor, key.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    let query = SshKeyQuery {
        user: alice_ref.clone(),
    };
    assert_eq!(
        ssh_keys::list_keys(&t.ctx, &bob_actor, query.clone(), PageRequest::first())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    let mut for_alice = add(P256);
    for_alice.user = alice_ref.clone();
    assert_eq!(
        ssh_keys::add_key(&t.ctx, &bob_actor, for_alice.clone())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    // Administrators and System.
    assert_eq!(
        ssh_keys::add_key(&t.ctx, &root_actor, for_alice)
            .await
            .unwrap()
            .user,
        alice
    );
    let listed = ssh_keys::list_keys(&t.ctx, &root_actor, query.clone(), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 2);
    assert_eq!(
        ssh_keys::list_keys(
            &t.ctx,
            &Actor::System,
            SshKeyQuery::default(),
            PageRequest::first()
        )
        .await
        .unwrap_err(),
        Error::invalid("user", codes::REQUIRED)
    );
    ssh_keys::delete_key(&t.ctx, &root_actor, key.id).await.unwrap();
    assert_eq!(
        ssh_keys::get_key(&t.ctx, &alice_actor, key.id).await.unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn tokens_need_the_user_scope_and_a_disabled_user_gets_no_key() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let actor = actor_of(&t, alice).await;
    let key = add_as(&t, &actor, ED25519).await.unwrap();
    let read = token_for(&t, alice, Scope::Category(Access::Read, ScopeCategory::User)).await;
    let other = token_for(&t, alice, Scope::Category(Access::Write, ScopeCategory::Issue)).await;
    let write = token_for(&t, alice, Scope::Category(Access::Write, ScopeCategory::User)).await;
    assert_eq!(ssh_keys::get_key(&t.ctx, &read, key.id).await.unwrap().id, key.id);
    assert_eq!(add_as(&t, &read, P256).await.unwrap_err(), Error::Forbidden);
    assert_eq!(
        ssh_keys::delete_key(&t.ctx, &read, key.id).await.unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        ssh_keys::list_keys(&t.ctx, &other, SshKeyQuery::default(), PageRequest::first())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert!(add_as(&t, &write, P256).await.is_ok());

    users::disable_user(&t.ctx, &Actor::System, alice.into())
        .await
        .unwrap();
    assert_eq!(
        ssh_keys::add_key(
            &t.ctx,
            &Actor::System,
            AddSshKey {
                user: Some(alice.into()),
                ..add(P384)
            }
        )
        .await
        .unwrap_err(),
        Error::Forbidden
    );
}

#[tokio::test]
async fn the_ssh_server_finds_the_actor_of_a_key_and_the_use_is_recorded() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let root = make_user(&t, "root", true).await;
    let key = add_as(&t, &actor_of(&t, alice).await, ED25519).await.unwrap();
    let admin_key = add_as(&t, &actor_of(&t, root).await, P256).await.unwrap();

    let blob = blob_of(ED25519);
    assert!(ssh_keys::is_known(&t.ctx, &blob).await.unwrap());
    // An offer records nothing.
    assert_eq!(
        ssh_keys::get_key(&t.ctx, &Actor::System, key.id)
            .await
            .unwrap()
            .last_used_at,
        None
    );

    let actor = ssh_keys::authenticate(&t.ctx, &blob).await.unwrap();
    assert_eq!(actor.user_id(), Some(alice));
    assert!(matches!(&actor, Actor::User(user) if !user.is_admin()));
    let admin = ssh_keys::authenticate(&t.ctx, &blob_of(P256)).await.unwrap();
    assert!(matches!(&admin, Actor::User(user) if user.is_admin() && user.id() == root));
    assert_eq!(used(&t, key.id).await, Some(super::T0));
    assert_eq!(used(&t, admin_key.id).await, Some(super::T0));

    // At most once a minute.
    t.clock.advance(Duration::from_secs(30));
    ssh_keys::authenticate_fingerprint(&t.ctx, ED25519_FP)
        .await
        .unwrap();
    assert_eq!(used(&t, key.id).await, Some(super::T0));
    t.clock.advance(Duration::from_secs(31));
    ssh_keys::authenticate_fingerprint(&t.ctx, ED25519_FP)
        .await
        .unwrap();
    assert_eq!(
        used(&t, key.id).await.unwrap().as_unix_millis(),
        super::T0.as_unix_millis() + 61_000
    );

    // Unknown keys, a disabled user's key and a deleted key all fail the same way.
    assert_eq!(
        ssh_keys::authenticate(&t.ctx, &blob_of(P384)).await.unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        ssh_keys::authenticate(&t.ctx, b"junk").await.unwrap_err(),
        Error::Unauthenticated
    );
    users::disable_user(&t.ctx, &Actor::System, alice.into())
        .await
        .unwrap();
    assert_eq!(
        ssh_keys::authenticate(&t.ctx, &blob).await.unwrap_err(),
        Error::Unauthenticated
    );
    assert!(!ssh_keys::is_known(&t.ctx, &blob).await.unwrap());
    users::enable_user(&t.ctx, &Actor::System, alice.into())
        .await
        .unwrap();
    assert!(ssh_keys::authenticate(&t.ctx, &blob).await.is_ok());
    ssh_keys::delete_key(&t.ctx, &Actor::System, key.id)
        .await
        .unwrap();
    assert_eq!(
        ssh_keys::authenticate(&t.ctx, &blob).await.unwrap_err(),
        Error::Unauthenticated
    );
}

#[tokio::test]
async fn a_user_holds_at_most_a_hundred_keys() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let actor = actor_of(&t, alice).await;
    for n in 0..ssh_keys::KEYS_PER_USER_MAX {
        let line = wire("ssh-ed25519", &[&[u8::try_from(n).unwrap(); 32]]);
        add_as(&t, &actor, &line).await.unwrap();
    }
    assert_eq!(
        add_as(&t, &actor, ED25519).await.unwrap_err(),
        Error::conflict(codes::LIMIT_REACHED)
    );
    let listed = ssh_keys::list_keys(
        &t.ctx,
        &actor,
        SshKeyQuery::default(),
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap();
    assert_eq!(listed.items.len(), 100);
    assert!(listed.next_cursor.is_none());
}

#[tokio::test]
async fn adding_and_deleting_are_events_and_security_log_entries() {
    let t = TestCtx::new().await;
    let alice = make_user(&t, "alice", false).await;
    let actor = actor_of(&t, alice).await;
    let key = add_as(&t, &actor, ED25519).await.unwrap();
    ssh_keys::delete_key(&t.ctx, &actor, key.id).await.unwrap();

    let log = security_log::list_own_security_log(
        &t.ctx,
        &actor,
        SecurityLogQuery::default(),
        PageRequest::first().with_limit(50),
    )
    .await
    .unwrap();
    let added = log
        .items
        .iter()
        .find(|e| e.kind == "ssh_key.added")
        .expect("added");
    assert_eq!(added.subject, Some(alice));
    assert_eq!(added.details["fingerprint"], ED25519_FP);
    assert_eq!(added.details["key_type"], "ssh-ed25519");
    let deleted = log
        .items
        .iter()
        .find(|e| e.kind == "ssh_key.deleted")
        .expect("deleted");
    assert_eq!(deleted.details["key_id"], key.id.get());
}
