//! The `ssh_keys` table: one unique fingerprint over user keys and deploy keys, the shape check of the two
//! kinds, and the cascade from the user (the rules are tested in `cove-core`).

use super::open_temp;
use super::repos::{repo, user};
use crate::ssh_keys::{self, NewUserKey};
use crate::{StoreError, Timestamp};

fn key<'a>(user: crate::ids::UserId, fingerprint: &'a str) -> NewUserKey<'a> {
    NewUserKey {
        user_id: user,
        title: "laptop",
        key_type: "ssh-ed25519",
        bits: 256,
        fingerprint,
        public_key: "ssh-ed25519 AAAA",
        now: Timestamp::UNIX_EPOCH,
        auth_source_id: None,
    }
}

#[tokio::test]
async fn a_fingerprint_exists_once_for_user_keys_and_deploy_keys() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let bob = user(&store, "bob").await;
    let repository = repo(&store, alice, "r", false).await.unwrap();

    let mut tx = store.write().await.unwrap();
    ssh_keys::insert_user_key(&mut tx, &key(alice, "SHA256:one"))
        .await
        .unwrap();
    tx.savepoint().await.unwrap();
    let again = ssh_keys::insert_user_key(&mut tx, &key(bob, "SHA256:one")).await;
    tx.rollback_to_savepoint().await.unwrap();
    assert!(matches!(again, Err(StoreError::Conflict { .. })), "{again:?}");
    tx.commit().await.unwrap();

    // A deploy key (E05.7 inserts them with its own functions) takes the same unique index.
    let mut tx = store.write().await.unwrap();
    sqlx::query(
        "INSERT INTO ssh_keys (kind, repository_id, title, key_type, bits, fingerprint, public_key, created_at) \
         VALUES ('deploy', $1, 'ci', 'ssh-ed25519', 256, 'SHA256:two', 'ssh-ed25519 BBBB', 0)",
    )
    .bind(repository)
    .execute(&mut tx)
    .await
    .unwrap();
    assert!(ssh_keys::fingerprint_taken(&mut tx, "SHA256:two").await.unwrap());
    tx.savepoint().await.unwrap();
    let clash = ssh_keys::insert_user_key(&mut tx, &key(bob, "SHA256:two")).await;
    tx.rollback_to_savepoint().await.unwrap();
    assert!(matches!(clash, Err(StoreError::Conflict { .. })), "{clash:?}");
    // The lookup of user keys does not find the deploy key.
    assert!(
        ssh_keys::find_user_key(&mut tx, "SHA256:two")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        ssh_keys::find_user_key(&mut tx, "SHA256:one")
            .await
            .unwrap()
            .is_some()
    );
    tx.commit().await.unwrap();
    store.close().await;
}

#[tokio::test]
async fn a_key_belongs_to_either_a_user_or_a_repository() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let repository = repo(&store, alice, "r", false).await.unwrap();
    for (kind, user_id, repository_id) in [
        ("user", None, None),
        ("user", Some(alice), Some(repository)),
        ("deploy", Some(alice), None),
        ("deploy", None, None),
        ("other", Some(alice), None),
    ] {
        let mut tx = store.write().await.unwrap();
        let result = sqlx::query(
            "INSERT INTO ssh_keys (kind, user_id, repository_id, title, key_type, bits, fingerprint, public_key, created_at) \
             VALUES ($1, $2, $3, 't', 'ssh-ed25519', 256, $4, 'k', 0)",
        )
        .bind(kind)
        .bind(user_id)
        .bind(repository_id)
        .bind(format!("SHA256:{kind}{user_id:?}{repository_id:?}"))
        .execute(&mut tx)
        .await;
        assert!(result.is_err(), "{kind} {user_id:?} {repository_id:?}");
    }
    store.close().await;
}

#[tokio::test]
async fn keys_go_with_their_user_and_use_is_recorded_at_most_once_a_gap() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let mut tx = store.write().await.unwrap();
    let id = ssh_keys::insert_user_key(&mut tx, &key(alice, "SHA256:one"))
        .await
        .unwrap();
    let t = |millis| Timestamp::from_unix_millis(millis);
    assert!(ssh_keys::touch(&mut tx, id, t(1_000), 60_000).await.unwrap());
    assert!(!ssh_keys::touch(&mut tx, id, t(30_000), 60_000).await.unwrap());
    assert!(ssh_keys::touch(&mut tx, id, t(61_000), 60_000).await.unwrap());
    assert_eq!(
        ssh_keys::get(&mut tx, id).await.unwrap().unwrap().last_used_at,
        Some(t(61_000))
    );
    assert_eq!(ssh_keys::count_of_user(&mut tx, alice).await.unwrap(), 1);
    tx.commit().await.unwrap();

    let mut tx = store.write().await.unwrap();
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(alice)
        .execute(&mut tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(ssh_keys::get(store.reader(), id).await.unwrap().is_none());
    store.close().await;
}
