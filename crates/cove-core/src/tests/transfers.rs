//! Transfers of repositories (E05.13): accepted, declined, cancelled, at once; the old location keeps
//! resolving; collaborators, tokens and storage after a transfer; who may do what.

use cove_git::repo_path;

use super::repos::{Fixture, invalid, token, user};
use super::repos_access::{bypassing, collaborate, make_user};
use crate::collaborators::{self, AddCollaborator};
use crate::events::Event;
use crate::orgs::{self, CreateOrganization, OrgVisibility};
use crate::repos::{self, RepoAccess, RepoRef, Repository, Role, StartTransfer, TransferStarted, Visibility};
use crate::tokens::{self, CreateToken};
use crate::users::UserRef;
use crate::{Actor, Error, PageRequest, RepoId, Scopes, UserId, codes};

fn to(repo: RepoId, new_owner: &str) -> StartTransfer {
    StartTransfer {
        repo: RepoRef::Id(repo),
        new_owner: UserRef::Name(new_owner.to_owned()),
    }
}

async fn private_repo(f: &Fixture, owner: UserId, name: &str) -> Repository {
    f.create(owner, name, Visibility::Private).await
}

async fn org(f: &Fixture, owner: UserId, name: &str, visibility: OrgVisibility) -> UserId {
    let input = CreateOrganization {
        name: name.to_owned(),
        visibility,
        ..Default::default()
    };
    orgs::create_organization(f.ctx(), &user(owner, false), input)
        .await
        .unwrap()
        .id
}

async fn pending(f: &Fixture, actor: &Actor, input: StartTransfer) -> repos::RepositoryTransfer {
    match repos::start_transfer(f.ctx(), actor, input).await.unwrap() {
        TransferStarted::Pending { transfer } => transfer,
        TransferStarted::Completed { repository } => panic!("completed at once: {repository:?}"),
    }
}

#[tokio::test]
async fn an_accepted_transfer_moves_the_repository_and_leaves_a_redirect() {
    let f = Fixture::new().await;
    let repo = private_repo(&f, f.alice, "tool").await;
    let carol = make_user(&f, "carol").await;
    collaborate(&f, repo.id, carol, Role::Write).await;
    collaborate(&f, repo.id, f.bob, Role::Read).await;
    let restricted = tokens::create_token(
        f.ctx(),
        &Actor::System,
        CreateToken {
            user: Some(f.alice.into()),
            name: "ci".into(),
            scopes: Scopes::parse("read:repository").unwrap(),
            repositories: Some(vec![repo.id]),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let path_before = repo_path(f.storage().repos_dir(), repo.id.get());
    f.take_events();

    let transfer = pending(&f, &user(f.alice, false), to(repo.id, "bob")).await;
    assert_eq!(
        (
            transfer.recipient.name.as_str(),
            transfer.owner.name.as_str(),
            transfer.doer.id
        ),
        ("bob", "alice", f.alice)
    );
    assert!(
        matches!(&f.take_events()[..], [e] if matches!(&e.event, Event::RepositoryTransferStarted(r) if r.recipient == f.bob))
    );
    // Bob sees it waiting and the transfer, not yet the repository's content.
    let incoming = repos::list_incoming_transfers(f.ctx(), &user(f.bob, false), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(incoming.items, std::slice::from_ref(&transfer));
    assert_eq!(
        repos::get_transfer(f.ctx(), &user(f.bob, false), RepoRef::Id(repo.id)).await,
        Ok(Some(transfer))
    );
    // Only one pending transfer.
    assert_eq!(
        repos::start_transfer(f.ctx(), &user(f.alice, false), to(repo.id, "carol"))
            .await
            .map(|_| ()),
        Err(Error::conflict(codes::TRANSFER_PENDING))
    );

    let moved = repos::accept_transfer(f.ctx(), &user(f.bob, false), RepoRef::name("alice", "tool"))
        .await
        .unwrap();
    assert_eq!((moved.id, moved.full_name.as_str()), (repo.id, "bob/tool"));
    assert_eq!(moved.permission, RepoAccess::Admin);
    let events = f.take_events();
    let kinds: Vec<&str> = events.iter().map(|e| e.event.kind()).collect();
    assert_eq!(
        kinds,
        ["repository.collaborator_removed", "repository.transferred"]
    );
    assert!(matches!(&events[0].event, Event::CollaboratorRemoved(e) if e.user == f.bob));
    assert!(
        matches!(&events[1].event, Event::RepositoryTransferred(e) if e.previous_owner == f.alice && e.owner == f.bob)
    );

    // The old location resolves for the services; nothing moved on disk.
    let via_old = repos::get_repository(f.ctx(), &user(f.bob, false), RepoRef::name("alice", "tool"))
        .await
        .unwrap();
    assert_eq!(via_old.id, repo.id);
    assert!(path_before.exists(), "the storage path is by id: nothing moves");
    // Alice lost her access, Carol kept her role, Bob is no collaborator of his own repository.
    assert_eq!(
        repos::get_repository(f.ctx(), &user(f.alice, false), RepoRef::Id(repo.id)).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        repos::get_repository(f.ctx(), &user(carol, false), RepoRef::Id(repo.id))
            .await
            .unwrap()
            .permission,
        RepoAccess::Write
    );
    let collaborators = collaborators::list_collaborators(
        f.ctx(),
        &user(f.bob, false),
        RepoRef::Id(repo.id),
        PageRequest::first(),
    )
    .await
    .unwrap();
    let names: Vec<UserId> = collaborators.items.iter().map(|c| c.user.id).collect();
    assert_eq!(names, [carol]);
    // The restricted token still names the repository (its holder lost access with the transfer).
    let actor = tokens::authenticate_token(f.ctx(), restricted.secret.expose())
        .await
        .unwrap();
    let Actor::Token(token) = actor else {
        panic!("a token actor");
    };
    assert_eq!(token.repositories(), Some(&[repo.id][..]));
    // A new repository of Alice's takes the old name back.
    f.create(f.alice, "tool", Visibility::Public).await;
    let now = repos::get_repository(f.ctx(), &Actor::System, RepoRef::name("alice", "tool"))
        .await
        .unwrap();
    assert_ne!(now.id, repo.id);
}

#[tokio::test]
async fn declined_and_cancelled_transfers_change_nothing() {
    let f = Fixture::new().await;
    let repo = private_repo(&f, f.alice, "keep").await;
    pending(&f, &user(f.alice, false), to(repo.id, "bob")).await;
    f.take_events();
    // Bob may not cancel, Alice may not decline (she is not the new owner).
    assert_eq!(
        repos::cancel_transfer(f.ctx(), &user(f.bob, false), RepoRef::Id(repo.id)).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        repos::decline_transfer(f.ctx(), &user(f.alice, false), RepoRef::Id(repo.id)).await,
        Err(Error::Forbidden)
    );
    repos::decline_transfer(f.ctx(), &user(f.bob, false), RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert!(matches!(&f.take_events()[..], [e] if matches!(e.event, Event::RepositoryTransferDeclined(_))));
    assert_eq!(
        repos::get_transfer(f.ctx(), &user(f.alice, false), RepoRef::Id(repo.id)).await,
        Ok(None)
    );
    assert_eq!(
        repos::accept_transfer(f.ctx(), &user(f.bob, false), RepoRef::Id(repo.id))
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );

    pending(&f, &user(f.alice, false), to(repo.id, "bob")).await;
    f.take_events();
    repos::cancel_transfer(f.ctx(), &user(f.alice, false), RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert!(matches!(&f.take_events()[..], [e] if matches!(e.event, Event::RepositoryTransferCancelled(_))));
    assert_eq!(
        repos::accept_transfer(f.ctx(), &user(f.bob, false), RepoRef::Id(repo.id))
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    let still = repos::get_repository(f.ctx(), &user(f.alice, false), RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert_eq!(still.full_name, "alice/keep");
    // The administrator cancels too.
    pending(&f, &user(f.alice, false), to(repo.id, "bob")).await;
    repos::cancel_transfer(f.ctx(), &user(f.admin, true), RepoRef::Id(repo.id))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_recipient_declines_a_private_repository_and_gets_it_described() {
    let f = Fixture::new().await;
    let repo = private_repo(&f, f.alice, "secret").await;
    pending(&f, &user(f.alice, false), to(repo.id, "bob")).await;
    // Bob cannot read the repository, but he may decline the offer by its name.
    assert_eq!(
        repos::get_repository(f.ctx(), &user(f.bob, false), RepoRef::name("alice", "secret"))
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    let kept =
        repos::decline_transfer_returning(f.ctx(), &user(f.bob, false), RepoRef::name("alice", "secret"))
            .await
            .unwrap();
    assert_eq!(
        (kept.id, kept.full_name.as_str(), kept.permission),
        (repo.id, "alice/secret", RepoAccess::Read)
    );
    assert_eq!(
        repos::decline_transfer_returning(f.ctx(), &user(f.bob, false), RepoRef::name("alice", "secret"))
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn transfers_to_organizations_and_at_once() {
    let f = Fixture::new().await;
    let acme = org(&f, f.alice, "acme", OrgVisibility::Private).await;
    org(&f, f.bob, "bobs", OrgVisibility::Public).await;
    // To an organization the actor owns: at once.
    let repo = private_repo(&f, f.alice, "lib").await;
    let started = repos::start_transfer(f.ctx(), &user(f.alice, false), to(repo.id, "acme"))
        .await
        .unwrap();
    let TransferStarted::Completed { repository } = started else {
        panic!("expected at once: {started:?}");
    };
    assert_eq!(repository.full_name, "acme/lib");
    assert_eq!(repository.owner.id, acme);
    // Owners of the organization administer it; others do not see it.
    assert_eq!(repository.permission, RepoAccess::Admin);
    let old = repos::get_repository(f.ctx(), &user(f.alice, false), RepoRef::name("alice", "lib"))
        .await
        .unwrap();
    assert_eq!(old.id, repo.id);

    // From the organization to an organization Alice does not own: pending, Bob accepts as its owner.
    let transfer = pending(&f, &user(f.alice, false), to(repo.id, "bobs")).await;
    assert_eq!(transfer.recipient_kind, repos::OwnerKind::Organization);
    let incoming = repos::list_incoming_transfers(f.ctx(), &user(f.bob, false), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(incoming.items.len(), 1);
    let moved = repos::accept_transfer(f.ctx(), &user(f.bob, false), RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert_eq!(moved.full_name, "bobs/lib");
    // The private organization's old location still leads there.
    let via = repos::get_repository(f.ctx(), &user(f.bob, false), RepoRef::name("acme", "lib"))
        .await
        .unwrap();
    assert_eq!(via.id, repo.id);

    // An administrator moves a repository to anyone at once.
    let other = private_repo(&f, f.alice, "other").await;
    let started = repos::start_transfer(f.ctx(), &user(f.admin, true), to(other.id, "bob"))
        .await
        .unwrap();
    assert!(matches!(started, TransferStarted::Completed { .. }));
    // An archived repository may be transferred as well.
    let archived = private_repo(&f, f.alice, "old").await;
    repos::archive_repository(f.ctx(), &user(f.alice, false), RepoRef::Id(archived.id))
        .await
        .unwrap();
    pending(&f, &user(f.alice, false), to(archived.id, "bob")).await;
}

#[tokio::test]
async fn who_may_start_and_what_is_refused() {
    let f = Fixture::new().await;
    let repo = private_repo(&f, f.alice, "tool").await;
    let carol = make_user(&f, "carol").await;
    collaborate(&f, repo.id, carol, Role::Admin).await;
    org(&f, f.bob, "hidden", OrgVisibility::Private).await;
    // An admin collaborator administers the repository but does not own it.
    assert_eq!(
        repos::start_transfer(f.ctx(), &user(carol, false), to(repo.id, "carol"))
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    assert_eq!(
        repos::start_transfer(f.ctx(), &user(f.bob, false), to(repo.id, "bob"))
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    assert_eq!(
        repos::start_transfer(f.ctx(), &Actor::Anonymous, to(repo.id, "bob"))
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    let read_token = token(f.alice, false, "read:repository", None, false);
    assert_eq!(
        repos::start_transfer(f.ctx(), &read_token, to(repo.id, "bob"))
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    for (new_owner, code) in [
        ("nobody", codes::UNKNOWN),
        ("hidden", codes::UNKNOWN),
        ("alice", codes::IS_OWNER),
    ] {
        assert_eq!(
            repos::start_transfer(f.ctx(), &user(f.alice, false), to(repo.id, new_owner))
                .await
                .map(|_| ()),
            Err(invalid(&[("new_owner", code)])),
            "{new_owner}"
        );
    }
    // The name must be free at the new owner, when starting and when accepting.
    let taken = f.create(f.bob, "tool", Visibility::Public).await;
    assert_eq!(
        repos::start_transfer(f.ctx(), &user(f.alice, false), to(repo.id, "bob"))
            .await
            .map(|_| ()),
        Err(Error::conflict(codes::NAME_TAKEN))
    );
    repos::delete_repository(f.ctx(), &user(f.bob, false), RepoRef::Id(taken.id))
        .await
        .unwrap();
    pending(&f, &user(f.alice, false), to(repo.id, "bob")).await;
    f.create(f.bob, "Tool", Visibility::Public).await;
    assert_eq!(
        repos::accept_transfer(f.ctx(), &user(f.bob, false), RepoRef::Id(repo.id))
            .await
            .map(|_| ()),
        Err(Error::conflict(codes::NAME_TAKEN))
    );
    // Someone unrelated learns nothing of the pending transfer.
    assert_eq!(
        repos::accept_transfer(f.ctx(), &user(carol, false), RepoRef::Id(repo.id))
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    let dave = make_user(&f, "dave").await;
    assert_eq!(
        repos::accept_transfer(f.ctx(), &user(dave, false), RepoRef::Id(repo.id))
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    assert_eq!(
        repos::get_transfer(f.ctx(), &user(dave, false), RepoRef::Id(repo.id)).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        repos::list_incoming_transfers(f.ctx(), &Actor::Anonymous, PageRequest::first())
            .await
            .map(|_| ()),
        Err(Error::Unauthenticated)
    );
    // A collaborator cannot be made from an organization (they are never users).
    let as_collaborator = collaborators::add_collaborator(
        f.ctx(),
        &user(f.alice, false),
        AddCollaborator {
            repo: RepoRef::Id(repo.id),
            user: UserRef::Name("hidden".into()),
            role: Role::Read,
        },
    )
    .await;
    assert_eq!(
        as_collaborator.map(|_| ()),
        Err(invalid(&[("user", codes::UNKNOWN)]))
    );
}

#[test]
fn every_transfer_service_calls_the_access_check() {
    let source = include_str!("../repos/transfer.rs");
    assert_eq!(bypassing(source), Vec::<String>::new());
    let names: Vec<String> = super::repos_access::top_level_functions(source)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        names,
        [
            "start_transfer",
            "accept_transfer",
            "decline_transfer",
            "decline_transfer_returning",
            "cancel_transfer",
            "get_transfer",
            "list_incoming_transfers",
        ]
    );
}
