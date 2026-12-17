//! Organizations, owner redirects and pending transfers (`0011_organizations.sql`): the one namespace of
//! users and organizations, kept by the database, the grants of organization owners, and what goes with
//! a deleted organization (the rules are tested in `cove-core`).

use super::open_temp;
use crate::ids::{RepoId, UserId};
use crate::orgs::{self, ListOrgs, NewOrg, OrgsVisible};
use crate::repos::{self, NewRepo, Visible};
use crate::transfers::{self, IncomingTransfers};
use crate::users::{self, NewUser};
use crate::{Store, StoreError, Timestamp};

async fn insert_user(store: &Store, name: &str, email: &str) -> Result<UserId, StoreError> {
    let mut tx = store.write().await.unwrap();
    let id = users::insert(
        &mut tx,
        &NewUser {
            name,
            lower_name: &name.to_lowercase(),
            email,
            lower_email: &email.to_lowercase(),
            display_name: "",
            is_admin: false,
            state: "active",
            password_hash: None,
            now: Timestamp::UNIX_EPOCH,
        },
    )
    .await?;
    tx.commit().await.unwrap();
    Ok(id)
}

async fn insert_org(store: &Store, name: &str, visibility: &str) -> Result<UserId, StoreError> {
    let mut tx = store.write().await.unwrap();
    let id = orgs::insert(
        &mut tx,
        &NewOrg {
            name,
            lower_name: &name.to_lowercase(),
            display_name: "",
            description: "",
            website: "",
            visibility,
            now: Timestamp::UNIX_EPOCH,
        },
    )
    .await?;
    tx.commit().await.unwrap();
    Ok(id)
}

async fn add_owner(store: &Store, org: UserId, user: UserId) {
    let mut tx = store.write().await.unwrap();
    orgs::add_owner(&mut tx, org, user, Timestamp::UNIX_EPOCH)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn repo(store: &Store, owner: UserId, name: &str, visibility: &str) -> RepoId {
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
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn one_namespace_for_users_and_organizations() {
    let (store, _dir) = open_temp().await;
    insert_user(&store, "Alice", "alice@example.com").await.unwrap();
    // Both orders, any case: the unique index of `users` refuses the second.
    assert!(
        insert_org(&store, "ALICE", "public")
            .await
            .unwrap_err()
            .is_conflict()
    );
    insert_org(&store, "Acme", "public").await.unwrap();
    assert!(
        insert_user(&store, "acme", "acme@example.com")
            .await
            .unwrap_err()
            .is_conflict()
    );
    // Organizations have no e-mail address: many share the empty one, users still may not share one.
    insert_org(&store, "Second", "private").await.unwrap();
    assert!(
        insert_user(&store, "bob", "ALICE@example.com")
            .await
            .unwrap_err()
            .is_conflict()
    );
    assert!(users::name_taken(store.reader(), "acme", None).await.unwrap());
    // The user queries do not see organizations.
    assert_eq!(
        users::get_by_lower_name(store.reader(), "acme").await.unwrap(),
        None
    );
    let owner = users::get_owner_by_lower_name(store.reader(), "acme")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(owner.kind, "organization");
}

#[tokio::test]
async fn concurrent_claims_of_one_name_leave_one_owner() {
    let (store, _dir) = open_temp().await;
    let (a, b) = tokio::join!(
        insert_user(&store, "Race", "race@example.com"),
        insert_org(&store, "race", "public"),
    );
    assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
    assert!(a.err().or(b.err()).unwrap().is_conflict());
}

#[tokio::test]
async fn owners_are_admins_and_private_organizations_hide_their_repositories() {
    let (store, _dir) = open_temp().await;
    let alice = insert_user(&store, "alice", "alice@example.com").await.unwrap();
    let bob = insert_user(&store, "bob", "bob@example.com").await.unwrap();
    let open = insert_org(&store, "open", "public").await.unwrap();
    let limited = insert_org(&store, "limited", "limited").await.unwrap();
    let secret = insert_org(&store, "secret", "private").await.unwrap();
    for org in [open, limited, secret] {
        add_owner(&store, org, alice).await;
    }
    let ids = [
        repo(&store, open, "a", "public").await,
        repo(&store, limited, "b", "public").await,
        repo(&store, secret, "c", "public").await,
    ];
    let grants = repos::grants(store.reader(), ids[2], Some(alice)).await.unwrap();
    assert!(grants.org_owner && grants.org_member);
    let grants = repos::grants(store.reader(), ids[2], Some(bob)).await.unwrap();
    assert!(!grants.org_owner && !grants.org_member);
    assert!(orgs::is_owner(store.reader(), secret, alice).await.unwrap());
    let shown = |visible| {
        let store = store.clone();
        async move {
            let rows = repos::list(
                store.reader(),
                &repos::ListRepos {
                    visible,
                    only: None,
                    viewer: None,
                    owner_lower_name: None,
                    visibility: None,
                    lower_name_prefix: None,
                    after: None,
                    limit: 100,
                },
            )
            .await
            .unwrap();
            rows.into_iter().map(|r| r.row.name).collect::<Vec<_>>()
        }
    };
    assert_eq!(shown(Visible::Public).await, ["a"]);
    assert_eq!(shown(Visible::SignedIn(bob)).await, ["a", "b"]);
    assert_eq!(shown(Visible::SignedIn(alice)).await, ["a", "b", "c"]);

    let names = |visible, member| {
        let store = store.clone();
        async move {
            let rows = orgs::list(
                store.reader(),
                &ListOrgs {
                    visible,
                    viewer: Some(alice),
                    member,
                    public_membership_only: false,
                    lower_name_prefix: None,
                    after: None,
                    limit: 10,
                },
            )
            .await
            .unwrap();
            rows.into_iter().map(|r| r.name).collect::<Vec<_>>()
        }
    };
    assert_eq!(names(OrgsVisible::Public, None).await, ["open"]);
    assert_eq!(names(OrgsVisible::SignedIn(bob), None).await, ["limited", "open"]);
    assert_eq!(
        names(OrgsVisible::SignedIn(alice), None).await,
        ["limited", "open", "secret"]
    );
    assert_eq!(names(OrgsVisible::All, Some(bob)).await, Vec::<String>::new());
}

#[tokio::test]
async fn redirects_transfers_and_what_goes_with_an_organization() {
    let (store, _dir) = open_temp().await;
    let alice = insert_user(&store, "alice", "alice@example.com").await.unwrap();
    let org = insert_org(&store, "acme", "public").await.unwrap();
    add_owner(&store, org, alice).await;
    let id = repo(&store, alice, "tool", "private").await;

    let mut tx = store.write().await.unwrap();
    orgs::add_owner_redirect(&mut tx, "oldacme", org, Timestamp::UNIX_EPOCH)
        .await
        .unwrap();
    transfers::insert(&mut tx, id, alice, org, Timestamp::UNIX_EPOCH)
        .await
        .unwrap();
    // One pending transfer per repository.
    tx.savepoint().await.unwrap();
    assert!(
        transfers::insert(&mut tx, id, alice, org, Timestamp::UNIX_EPOCH)
            .await
            .unwrap_err()
            .is_conflict()
    );
    tx.rollback_to_savepoint().await.unwrap();
    tx.commit().await.unwrap();
    let found = orgs::get_by_lower_name(store.reader(), "oldacme", Some(alice))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((found.id, found.viewer_owner), (org, true));
    let incoming = transfers::incoming(
        store.reader(),
        &IncomingTransfers {
            user: alice,
            after: None,
            limit: 10,
        },
    )
    .await
    .unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!(
        (
            incoming[0].recipient_name.as_str(),
            incoming[0].recipient_kind.as_str()
        ),
        ("acme", "organization")
    );

    // Deleting the organization takes its owners, old names and the transfers to it.
    let mut tx = store.write().await.unwrap();
    orgs::delete(&mut tx, org).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(transfers::get(store.reader(), id).await.unwrap(), None);
    assert_eq!(
        orgs::get_by_lower_name(store.reader(), "oldacme", None)
            .await
            .unwrap(),
        None
    );
    assert!(!orgs::is_owner(store.reader(), org, alice).await.unwrap());
}
