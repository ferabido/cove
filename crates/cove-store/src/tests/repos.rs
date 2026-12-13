//! The `repositories` table: constraints and the list query (the rules are tested in `cove-core`).

use super::open_temp;
use crate::ids::{RepoId, UserId};
use crate::repos::{self, ListRepos, NewRepo, RepoUpdate, Visible};
use crate::users::{self, NewUser};
use crate::{Store, StoreError, Timestamp};

async fn user(store: &Store, name: &str) -> UserId {
    let mut tx = store.write().await.unwrap();
    let email = format!("{name}@example.com");
    let id = users::insert(
        &mut tx,
        &NewUser {
            name,
            lower_name: &name.to_lowercase(),
            email: &email,
            lower_email: &email,
            display_name: "",
            is_admin: false,
            state: "active",
            password_hash: None,
            now: Timestamp::UNIX_EPOCH,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

async fn repo(store: &Store, owner: UserId, name: &str, is_private: bool) -> Result<RepoId, StoreError> {
    let mut tx = store.write().await.unwrap();
    let id = repos::insert(
        &mut tx,
        &NewRepo {
            owner_id: owner,
            name,
            lower_name: &name.to_lowercase(),
            description: "",
            is_private,
            default_branch: "main",
            object_format: "sha1",
            now: Timestamp::UNIX_EPOCH,
        },
    )
    .await?;
    tx.commit().await.unwrap();
    Ok(id)
}

fn list_all() -> ListRepos<'static> {
    ListRepos {
        visible: Visible::All,
        only: None,
        owner_lower_name: None,
        is_private: None,
        lower_name_prefix: None,
        after: None,
        limit: 100,
    }
}

async fn names(store: &Store, filter: &ListRepos<'_>) -> Vec<String> {
    repos::list(store.reader(), filter)
        .await
        .unwrap()
        .into_iter()
        .map(|row| format!("{}/{}", row.owner_name, row.name))
        .collect()
}

#[tokio::test]
async fn names_are_unique_per_owner_in_lowercase() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let bob = user(&store, "bob").await;
    let first = repo(&store, alice, "Demo", false).await.unwrap();
    assert!(matches!(
        repo(&store, alice, "DEMO", false).await,
        Err(StoreError::Conflict { .. })
    ));
    repo(&store, bob, "demo", true).await.unwrap();

    let reader = store.reader();
    assert!(repos::name_taken(reader, alice, "demo", None).await.unwrap());
    assert!(
        !repos::name_taken(reader, alice, "demo", Some(first))
            .await
            .unwrap()
    );
    assert!(!repos::name_taken(reader, alice, "other", None).await.unwrap());

    let row = repos::get_by_name(reader, "alice", "demo")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (row.id, row.owner_name.as_str(), row.name.as_str()),
        (first, "alice", "Demo")
    );
    assert!(row.is_empty);
    assert_eq!(row.git_size, 0);
    assert_eq!(repos::get(reader, RepoId::new(999)).await.unwrap(), None);
    store.close().await;
}

#[tokio::test]
async fn constraints_hold() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let id = repo(&store, alice, "demo", false).await.unwrap();

    // An owner with repositories cannot be deleted; an unknown owner cannot own one.
    let mut tx = store.write().await.unwrap();
    let result = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(alice)
        .execute(&mut tx)
        .await;
    assert!(result.is_err());
    tx.rollback().await.unwrap();
    assert!(matches!(
        repo(&store, UserId::new(999), "x", false).await,
        Err(StoreError::ForeignKey { .. })
    ));

    // Unknown object formats are refused.
    let mut tx = store.write().await.unwrap();
    let result = sqlx::query("UPDATE repositories SET object_format = 'md5' WHERE id = $1")
        .bind(id)
        .execute(&mut tx)
        .await;
    assert!(result.is_err());
    tx.rollback().await.unwrap();

    // Update and delete.
    let mut tx = store.write().await.unwrap();
    let update = RepoUpdate {
        name: "Renamed",
        lower_name: "renamed",
        description: "text",
        is_private: true,
        default_branch: "dev",
        now: Timestamp::from_unix_millis(5),
    };
    repos::update(&mut tx, id, &update).await.unwrap();
    tx.commit().await.unwrap();
    let row = repos::get(store.reader(), id).await.unwrap().unwrap();
    assert_eq!(
        (
            row.name.as_str(),
            row.description.as_str(),
            row.is_private,
            row.default_branch.as_str()
        ),
        ("Renamed", "text", true, "dev")
    );
    assert_eq!(row.updated_at, Timestamp::from_unix_millis(5));
    let mut tx = store.write().await.unwrap();
    repos::delete(&mut tx, id).await.unwrap();
    assert!(matches!(
        repos::delete(&mut tx, id).await,
        Err(StoreError::NotFound)
    ));
    tx.commit().await.unwrap();
    assert_eq!(repos::get(store.reader(), id).await.unwrap(), None);
    store.close().await;
}

#[tokio::test]
async fn the_list_filters_and_pages() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let bob = user(&store, "bob").await;
    let a = repo(&store, alice, "b", false).await.unwrap();
    let b_priv = repo(&store, bob, "a_x", true).await.unwrap();
    repo(&store, bob, "B", false).await.unwrap();
    repo(&store, alice, "ax", true).await.unwrap();

    // Byte order of the lowercase names: `_` (0x5F) before `x`.
    assert_eq!(
        names(&store, &list_all()).await,
        ["bob/a_x", "alice/ax", "alice/b", "bob/B"]
    );
    let public = ListRepos {
        visible: Visible::Public,
        ..list_all()
    };
    assert_eq!(names(&store, &public).await, ["alice/b", "bob/B"]);
    let bobs_view = ListRepos {
        visible: Visible::PublicOrOwnedBy(bob),
        ..list_all()
    };
    assert_eq!(names(&store, &bobs_view).await, ["bob/a_x", "alice/b", "bob/B"]);
    let only = [a, b_priv];
    let restricted = ListRepos {
        only: Some(&only),
        ..list_all()
    };
    assert_eq!(names(&store, &restricted).await, ["bob/a_x", "alice/b"]);
    let nothing = ListRepos {
        only: Some(&[]),
        ..list_all()
    };
    assert!(names(&store, &nothing).await.is_empty());
    let owner = ListRepos {
        owner_lower_name: Some("bob"),
        is_private: Some(false),
        ..list_all()
    };
    assert_eq!(names(&store, &owner).await, ["bob/B"]);
    // `_` and `%` are characters, not wildcards.
    let prefix = ListRepos {
        lower_name_prefix: Some("a_"),
        ..list_all()
    };
    assert_eq!(names(&store, &prefix).await, ["bob/a_x"]);

    // Keyset pages: after ("b", id of alice/b) comes bob/B (same lowercase name, larger id).
    let after = ListRepos {
        after: Some(("b", a)),
        limit: 1,
        ..list_all()
    };
    assert_eq!(names(&store, &after).await, ["bob/B"]);
    store.close().await;
}
