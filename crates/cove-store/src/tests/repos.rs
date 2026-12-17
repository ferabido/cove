//! The `repositories` and `repository_collaborators` tables: constraints, the grants read with a row, the
//! list query, redirects of old names, the archive flag and the holders of restricted tokens (the rules
//! are tested in `cove-core`).

use super::open_temp;
use crate::collaborators::{self, ListCollaborators};
use crate::ids::{RepoId, UserId};
use crate::repos::{self, ListRepos, NewRepo, RepoGrants, RepoUpdate, Visible};
use crate::tokens::{self, NewToken, RestrictedHolder};
use crate::users::{self, NewUser};
use crate::{Store, StoreError, Timestamp};

pub(super) async fn user(store: &Store, name: &str) -> UserId {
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

pub(super) async fn repo(
    store: &Store,
    owner: UserId,
    name: &str,
    is_private: bool,
) -> Result<RepoId, StoreError> {
    let visibility = if is_private { "private" } else { "public" };
    repo_with(store, owner, name, visibility).await
}

async fn repo_with(store: &Store, owner: UserId, name: &str, visibility: &str) -> Result<RepoId, StoreError> {
    let mut tx = store.write().await.unwrap();
    let id = repos::insert(
        &mut tx,
        &NewRepo {
            owner_id: owner,
            name,
            lower_name: &name.to_lowercase(),
            description: "",
            visibility,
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
        viewer: None,
        owner_lower_name: None,
        visibility: None,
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
        .map(|listed| format!("{}/{}", listed.row.owner_name, listed.row.name))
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
    assert_eq!(row.visibility, "public");
    assert_eq!(row.website, "");
    assert!(!row.archived);
    assert_eq!(row.archived_at, None);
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

    // Unknown object formats and visibilities are refused.
    let mut tx = store.write().await.unwrap();
    tx.savepoint().await.unwrap();
    let result = sqlx::query("UPDATE repositories SET object_format = 'md5' WHERE id = $1")
        .bind(id)
        .execute(&mut tx)
        .await;
    assert!(result.is_err());
    tx.rollback_to_savepoint().await.unwrap();
    assert!(matches!(
        repos::set_visibility(&mut tx, id, "secret", Timestamp::UNIX_EPOCH).await,
        Err(StoreError::Constraint { .. })
    ));
    tx.rollback().await.unwrap();
    let mut tx = store.write().await.unwrap();
    repos::set_visibility(&mut tx, id, "internal", Timestamp::from_unix_millis(3))
        .await
        .unwrap();
    assert!(matches!(
        repos::set_visibility(&mut tx, RepoId::new(999), "public", Timestamp::UNIX_EPOCH).await,
        Err(StoreError::NotFound)
    ));
    tx.commit().await.unwrap();
    let row = repos::get(store.reader(), id).await.unwrap().unwrap();
    assert_eq!(
        (row.visibility.as_str(), row.updated_at),
        ("internal", Timestamp::from_unix_millis(3))
    );

    // Update and delete.
    let mut tx = store.write().await.unwrap();
    let update = RepoUpdate {
        name: "Renamed",
        lower_name: "renamed",
        description: "text",
        website: "https://example.com",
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
            row.website.as_str(),
            row.visibility.as_str(),
            row.default_branch.as_str()
        ),
        ("Renamed", "text", "https://example.com", "internal", "dev")
    );
    assert_eq!(row.updated_at, Timestamp::from_unix_millis(5));

    // The archive flag and its time go together.
    let mut tx = store.write().await.unwrap();
    let at = Timestamp::from_unix_millis(7);
    repos::set_archived(&mut tx, id, Some(at), at).await.unwrap();
    tx.commit().await.unwrap();
    let row = repos::get(store.reader(), id).await.unwrap().unwrap();
    assert_eq!(
        (row.archived, row.archived_at, row.updated_at),
        (true, Some(at), at)
    );
    let mut tx = store.write().await.unwrap();
    let later = Timestamp::from_unix_millis(9);
    repos::set_archived(&mut tx, id, None, later).await.unwrap();
    assert!(matches!(
        repos::set_archived(&mut tx, RepoId::new(999), None, later).await,
        Err(StoreError::NotFound)
    ));
    tx.commit().await.unwrap();
    let row = repos::get(store.reader(), id).await.unwrap().unwrap();
    assert_eq!(
        (row.archived, row.archived_at, row.updated_at),
        (false, None, later)
    );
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
    let carol = user(&store, "carol").await;
    let a = repo(&store, alice, "b", false).await.unwrap();
    let b_priv = repo(&store, bob, "a_x", true).await.unwrap();
    repo(&store, bob, "B", false).await.unwrap();
    let a_priv = repo(&store, alice, "ax", true).await.unwrap();
    repo_with(&store, alice, "c-int", "internal").await.unwrap();
    collaborate(&store, a_priv, carol, "write").await;

    // Byte order of the lowercase names: `_` (0x5F) before `x`.
    assert_eq!(
        names(&store, &list_all()).await,
        ["bob/a_x", "alice/ax", "alice/b", "bob/B", "alice/c-int"]
    );
    let public = ListRepos {
        visible: Visible::Public,
        ..list_all()
    };
    assert_eq!(names(&store, &public).await, ["alice/b", "bob/B"]);
    let bobs_view = ListRepos {
        visible: Visible::SignedIn(bob),
        ..list_all()
    };
    assert_eq!(
        names(&store, &bobs_view).await,
        ["bob/a_x", "alice/b", "bob/B", "alice/c-int"]
    );
    // A collaborator sees the private repository shared with them, and the grants come with it.
    let carols_view = ListRepos {
        visible: Visible::SignedIn(carol),
        viewer: Some(carol),
        ..list_all()
    };
    assert_eq!(
        names(&store, &carols_view).await,
        ["alice/ax", "alice/b", "bob/B", "alice/c-int"]
    );
    let roles: Vec<Option<String>> = repos::list(store.reader(), &carols_view)
        .await
        .unwrap()
        .into_iter()
        .map(|listed| listed.grants.collaborator_role)
        .collect();
    assert_eq!(roles, [Some("write".to_owned()), None, None, None]);
    let internal = ListRepos {
        visibility: Some("internal"),
        ..list_all()
    };
    assert_eq!(names(&store, &internal).await, ["alice/c-int"]);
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
        visibility: Some("public"),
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

#[tokio::test]
async fn names_resolve_through_redirects_until_a_repository_takes_them() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let bob = user(&store, "bob").await;
    let current = repo(&store, alice, "current", false).await.unwrap();
    let mut tx = store.write().await.unwrap();
    let now = Timestamp::from_unix_millis(1);
    repos::add_redirect(&mut tx, alice, "old", current, now)
        .await
        .unwrap();
    repos::add_redirect(&mut tx, alice, "older", current, now)
        .await
        .unwrap();
    // Bob's old name may lead to Alice's repository (a transfer, M11).
    repos::add_redirect(&mut tx, bob, "moved", current, now)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let reader = store.reader();
    for (owner, name) in [
        ("alice", "current"),
        ("alice", "old"),
        ("alice", "older"),
        ("bob", "moved"),
    ] {
        let row = repos::get_by_name(reader, owner, name).await.unwrap().unwrap();
        assert_eq!(
            (row.id, row.name.as_str()),
            (current, "current"),
            "{owner}/{name}"
        );
    }
    assert_eq!(repos::get_by_name(reader, "bob", "old").await.unwrap(), None);
    assert_eq!(
        repos::redirects_to(reader, current, 10).await.unwrap(),
        [
            ("alice".to_owned(), "old".to_owned()),
            ("alice".to_owned(), "older".to_owned()),
            ("bob".to_owned(), "moved".to_owned()),
        ]
    );

    // A repository of the name wins over the redirect; adding the redirect again moves it.
    let other = repo(&store, alice, "old", false).await.unwrap();
    let row = repos::get_by_name(reader, "alice", "old").await.unwrap().unwrap();
    assert_eq!(row.id, other);
    let mut tx = store.write().await.unwrap();
    repos::add_redirect(&mut tx, alice, "older", other, now)
        .await
        .unwrap();
    assert!(repos::delete_redirect(&mut tx, alice, "old").await.unwrap());
    assert!(!repos::delete_redirect(&mut tx, alice, "old").await.unwrap());
    tx.commit().await.unwrap();
    let row = repos::get_by_name(reader, "alice", "older")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.id, other);

    // Deleting a repository deletes its redirects.
    let mut tx = store.write().await.unwrap();
    repos::delete(&mut tx, current).await.unwrap();
    tx.commit().await.unwrap();
    assert!(repos::redirects_to(reader, current, 10).await.unwrap().is_empty());
    assert_eq!(repos::get_by_name(reader, "bob", "moved").await.unwrap(), None);
    store.close().await;
}

#[tokio::test]
async fn the_holders_of_tokens_restricted_to_a_repository() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let bob = user(&store, "bob").await;
    let carol = user(&store, "carol").await;
    let id = repo(&store, alice, "demo", false).await.unwrap();
    let elsewhere = repo(&store, alice, "elsewhere", false).await.unwrap();
    let mut tx = store.write().await.unwrap();
    for (owner, name, restricted, expires_at, repo) in [
        (bob, "one", true, None, id),
        (bob, "two", true, Some(100), id),
        (bob, "gone", true, Some(10), id),
        (alice, "mine", true, None, id),
        (carol, "other repo", true, None, elsewhere),
        // Rows of an unrestricted token do not restrict it.
        (carol, "unrestricted", false, None, id),
    ] {
        let token = tokens::insert(
            &mut tx,
            &NewToken {
                user_id: owner,
                name,
                lower_name: name,
                prefix: "abcdefgh",
                token_hash: name,
                scopes: "all",
                read_only: false,
                restricted,
                expires_at: expires_at.map(Timestamp::from_unix_millis),
                now: Timestamp::UNIX_EPOCH,
                oauth_grant_id: None,
                audience: None,
            },
        )
        .await
        .unwrap();
        tokens::insert_repositories(&mut tx, token, &[repo])
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    collaborate(&store, id, bob, "read").await;
    collaborate(&store, elsewhere, alice, "admin").await;

    let holders = tokens::restricted_to(store.reader(), id, Timestamp::from_unix_millis(50), 10)
        .await
        .unwrap();
    assert_eq!(
        holders,
        [
            RestrictedHolder {
                user_id: alice,
                is_admin: false,
                tokens: 1,
                grants: RepoGrants::default(),
            },
            RestrictedHolder {
                user_id: bob,
                is_admin: false,
                tokens: 2,
                grants: RepoGrants {
                    collaborator_role: Some("read".to_owned()),
                    ..Default::default()
                },
            },
        ]
    );
    let first = tokens::restricted_to(store.reader(), id, Timestamp::from_unix_millis(50), 1)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);
    store.close().await;
}

async fn collaborate(store: &Store, repo: RepoId, user: UserId, role: &str) {
    let mut tx = store.write().await.unwrap();
    collaborators::insert(&mut tx, repo, user, role, Timestamp::from_unix_millis(1))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn grants_are_read_with_the_row_for_a_viewer() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let bob = user(&store, "bob").await;
    let id = repo(&store, alice, "demo", true).await.unwrap();
    collaborate(&store, id, bob, "admin").await;
    let reader = store.reader();
    let as_bob = repos::get_with_grants(reader, id, Some(bob))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(as_bob.grants.collaborator_role.as_deref(), Some("admin"));
    assert_eq!(as_bob.row, repos::get(reader, id).await.unwrap().unwrap());
    for viewer in [None, Some(alice), Some(UserId::new(999))] {
        let got = repos::get_by_name_with_grants(reader, "alice", "demo", viewer)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.grants, RepoGrants::default(), "{viewer:?}");
    }
    assert_eq!(
        repos::get_with_grants(reader, RepoId::new(999), Some(bob))
            .await
            .unwrap(),
        None
    );
    store.close().await;
}

#[tokio::test]
async fn collaborators_are_stored_once_per_repository_and_user() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let bob = user(&store, "Bob").await;
    let carol = user(&store, "carol").await;
    let id = repo(&store, alice, "demo", true).await.unwrap();
    collaborate(&store, id, carol, "read").await;
    collaborate(&store, id, bob, "write").await;

    let mut tx = store.write().await.unwrap();
    tx.savepoint().await.unwrap();
    assert!(matches!(
        collaborators::insert(&mut tx, id, bob, "admin", Timestamp::UNIX_EPOCH).await,
        Err(StoreError::Conflict { .. })
    ));
    tx.rollback_to_savepoint().await.unwrap();
    tx.savepoint().await.unwrap();
    assert!(matches!(
        collaborators::insert(&mut tx, RepoId::new(999), bob, "read", Timestamp::UNIX_EPOCH).await,
        Err(StoreError::ForeignKey { .. })
    ));
    tx.rollback_to_savepoint().await.unwrap();
    assert!(matches!(
        collaborators::insert(&mut tx, id, alice, "owner", Timestamp::UNIX_EPOCH).await,
        Err(StoreError::Constraint { .. })
    ));
    tx.rollback().await.unwrap();

    let mut tx = store.write().await.unwrap();
    collaborators::set_role(&mut tx, id, bob, "admin", Timestamp::from_unix_millis(9))
        .await
        .unwrap();
    assert!(matches!(
        collaborators::set_role(&mut tx, id, alice, "admin", Timestamp::UNIX_EPOCH).await,
        Err(StoreError::NotFound)
    ));
    tx.commit().await.unwrap();
    let reader = store.reader();
    let row = collaborators::get(reader, id, bob).await.unwrap().unwrap();
    assert_eq!(
        (
            row.user_name.as_str(),
            row.role.as_str(),
            row.created_at,
            row.updated_at
        ),
        (
            "Bob",
            "admin",
            Timestamp::from_unix_millis(1),
            Timestamp::from_unix_millis(9)
        )
    );
    assert_eq!(
        collaborators::role_of(reader, id, carol)
            .await
            .unwrap()
            .as_deref(),
        Some("read")
    );
    assert_eq!(collaborators::role_of(reader, id, alice).await.unwrap(), None);

    // Pages by lowercase name, then id.
    let first = ListCollaborators {
        repository_id: id,
        after: None,
        limit: 1,
    };
    let page: Vec<String> = collaborators::list(reader, &first)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.user_name)
        .collect();
    assert_eq!(page, ["Bob"]);
    let rest = ListCollaborators {
        after: Some(("bob", bob)),
        limit: 10,
        ..first
    };
    let page: Vec<String> = collaborators::list(reader, &rest)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.user_name)
        .collect();
    assert_eq!(page, ["carol"]);

    // Removing one, then the repository with the rest.
    let mut tx = store.write().await.unwrap();
    collaborators::delete(&mut tx, id, carol).await.unwrap();
    assert!(matches!(
        collaborators::delete(&mut tx, id, carol).await,
        Err(StoreError::NotFound)
    ));
    repos::delete(&mut tx, id).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(collaborators::get(store.reader(), id, bob).await.unwrap(), None);
    store.close().await;
}

#[tokio::test]
async fn a_push_is_recorded_without_touching_the_settings() {
    let (store, _dir) = open_temp().await;
    let alice = user(&store, "alice").await;
    let id = repo(&store, alice, "demo", false).await.unwrap();
    let before = repos::get(store.reader(), id).await.unwrap().unwrap();
    assert_eq!(before.pushed_at, None);

    let now = Timestamp::from_unix_millis(5_000);
    let mut tx = store.write().await.unwrap();
    let push = |branch| repos::PushRecord {
        is_empty: false,
        git_size: 1234,
        default_branch: branch,
        now,
    };
    repos::record_push(&mut tx, id, &push(None)).await.unwrap();
    tx.commit().await.unwrap();
    let row = repos::get(store.reader(), id).await.unwrap().unwrap();
    assert_eq!(
        (row.is_empty, row.git_size, row.pushed_at),
        (false, 1234, Some(now))
    );
    assert_eq!(row.default_branch, before.default_branch);
    assert_eq!(row.updated_at, before.updated_at);

    let mut tx = store.write().await.unwrap();
    repos::record_push(&mut tx, id, &push(Some("trunk")))
        .await
        .unwrap();
    assert!(matches!(
        repos::record_push(&mut tx, RepoId::new(999), &push(None)).await,
        Err(StoreError::NotFound)
    ));
    tx.commit().await.unwrap();
    let row = repos::get(store.reader(), id).await.unwrap().unwrap();
    assert_eq!(row.default_branch, "trunk");
    store.close().await;
}
