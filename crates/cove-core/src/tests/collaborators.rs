//! Collaborators (E05.5): adding, changing, removing, listing and leaving, who may do it, the errors and
//! the events. What a role allows is tested with the access check (`repos_access.rs`, `repos/access.rs`).

use cove_store::count_queries;

use super::repos::{Fixture, invalid, token, user};
use super::repos_access::make_user;
use crate::collaborators::{
    self, AddCollaborator, Collaborator, RemoveCollaborator, Role, SetCollaboratorRole,
};
use crate::events::Event;
use crate::repos::{self, RepoAccess, RepoRef, Visibility};
use crate::users::{self, UserRef};
use crate::{Actor, Error, PageRequest, RepoId, UserId, codes};

fn add(repo: RepoId, user: UserId, role: Role) -> AddCollaborator {
    AddCollaborator {
        repo: repo.into(),
        user: user.into(),
        role,
    }
}

fn set(repo: RepoId, user: UserId, role: Role) -> SetCollaboratorRole {
    SetCollaboratorRole {
        repo: repo.into(),
        user: user.into(),
        role,
    }
}

fn remove(repo: RepoId, user: UserId) -> RemoveCollaborator {
    RemoveCollaborator {
        repo: repo.into(),
        user: user.into(),
    }
}

/// The names and roles of every collaborator, read page by page with a page size of one.
async fn roster(f: &Fixture, actor: &Actor, repo: RepoId) -> Result<Vec<(String, Role)>, Error> {
    let mut all = Vec::new();
    let mut page = PageRequest::first().with_limit(1);
    loop {
        let got = collaborators::list_collaborators(f.ctx(), actor, repo.into(), page).await?;
        all.extend(got.items.into_iter().map(|c| (c.user.name, c.role)));
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(1),
            None => return Ok(all),
        }
    }
}

/// The level `who` has on `repo`, or the error.
async fn level(f: &Fixture, who: UserId, repo: RepoId) -> Result<RepoAccess, Error> {
    repos::get_repository(f.ctx(), &user(who, false), repo.into())
        .await
        .map(|repo| repo.permission)
}

#[tokio::test]
async fn admins_add_change_list_and_remove_collaborators() {
    let f = Fixture::new().await;
    let carol = make_user(&f, "Carol").await;
    let dave = make_user(&f, "dave").await;
    let repo = f.create(f.alice, "secret", Visibility::Private).await;
    let alice = user(f.alice, false);
    f.take_events();
    assert_eq!(level(&f, f.bob, repo.id).await, Err(Error::NotFound));

    // The owner adds Bob by name and Carol by id; the repository by name works as well.
    let input = AddCollaborator {
        repo: RepoRef::name("ALICE", "Secret"),
        user: UserRef::Name("BOB".into()),
        role: Role::Read,
    };
    let added = collaborators::add_collaborator(f.ctx(), &alice, input)
        .await
        .unwrap();
    assert_eq!(
        (
            added.repository,
            added.user.id,
            added.user.name.as_str(),
            added.role
        ),
        (repo.id, f.bob, "bob", Role::Read)
    );
    assert_eq!(added.created_at, added.updated_at);
    assert_eq!(level(&f, f.bob, repo.id).await, Ok(RepoAccess::Read));
    collaborators::add_collaborator(f.ctx(), &alice, add(repo.id, carol, Role::Admin))
        .await
        .unwrap();
    let events = f.take_events();
    assert_eq!(events.len(), 2);
    match &events[0].event {
        Event::CollaboratorAdded(event) => {
            assert_eq!(
                (event.repository, event.user, event.role),
                (repo.id, f.bob, Role::Read)
            );
            assert_eq!(events[0].event.kind(), "repository.collaborator_added");
        }
        other => panic!("unexpected event {other:?}"),
    }

    // Carol, an admin collaborator, manages the others.
    let carol_actor = user(carol, false);
    collaborators::add_collaborator(f.ctx(), &carol_actor, add(repo.id, dave, Role::Write))
        .await
        .unwrap();
    assert_eq!(level(&f, dave, repo.id).await, Ok(RepoAccess::Write));
    let changed =
        collaborators::set_collaborator_role(f.ctx(), &carol_actor, set(repo.id, f.bob, Role::Admin))
            .await
            .unwrap();
    assert_eq!((changed.role, changed.user.id), (Role::Admin, f.bob));
    assert_eq!(level(&f, f.bob, repo.id).await, Ok(RepoAccess::Admin));
    let events = f.take_events();
    match &events[1].event {
        Event::CollaboratorChanged(event) => {
            assert_eq!(
                (event.user, event.role, event.previous_role),
                (f.bob, Role::Admin, Role::Read)
            );
        }
        other => panic!("unexpected event {other:?}"),
    }
    // The same role again changes nothing and publishes nothing.
    let same = collaborators::set_collaborator_role(f.ctx(), &alice, set(repo.id, f.bob, Role::Admin))
        .await
        .unwrap();
    assert_eq!(same, changed);
    assert!(f.take_events().is_empty());

    // Ordered by name without regard to case, one page at a time.
    assert_eq!(
        roster(&f, &alice, repo.id).await.unwrap(),
        [
            ("bob".to_owned(), Role::Admin),
            ("Carol".to_owned(), Role::Admin),
            ("dave".to_owned(), Role::Write),
        ]
    );

    // Removing takes the access away; an admin collaborator may remove themself.
    collaborators::remove_collaborator(f.ctx(), &alice, remove(repo.id, dave))
        .await
        .unwrap();
    assert_eq!(level(&f, dave, repo.id).await, Err(Error::NotFound));
    collaborators::remove_collaborator(f.ctx(), &carol_actor, remove(repo.id, carol))
        .await
        .unwrap();
    assert_eq!(level(&f, carol, repo.id).await, Err(Error::NotFound));
    let events = f.take_events();
    assert!(matches!(
        events.as_slice(),
        [first, second]
            if matches!(&first.event, Event::CollaboratorRemoved(e) if e.user == dave && e.role == Role::Write && !e.left)
            && matches!(&second.event, Event::CollaboratorRemoved(e) if e.user == carol && e.role == Role::Admin)
    ));
    assert_eq!(
        roster(&f, &Actor::System, repo.id).await.unwrap(),
        [("bob".to_owned(), Role::Admin)]
    );

    // Deleting the repository takes its collaborators with it; a new one of the same name has none.
    repos::delete_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    let again = f.create(f.alice, "secret", Visibility::Private).await;
    assert_eq!(level(&f, f.bob, again.id).await, Err(Error::NotFound));
    assert!(roster(&f, &alice, again.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_errors_say_what_is_wrong() {
    let f = Fixture::new().await;
    let carol = make_user(&f, "carol").await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let alice = user(f.alice, false);
    collaborators::add_collaborator(f.ctx(), &alice, add(repo.id, f.bob, Role::Read))
        .await
        .unwrap();
    users::disable_user(f.ctx(), &Actor::System, carol.into())
        .await
        .unwrap();
    f.take_events();

    let unknown = AddCollaborator {
        repo: repo.id.into(),
        user: UserRef::Name("nobody".into()),
        role: Role::Read,
    };
    for (input, error) in [
        (unknown, invalid(&[("user", codes::UNKNOWN)])),
        (
            add(repo.id, carol, Role::Read),
            invalid(&[("user", codes::DISABLED)]),
        ),
        (
            add(repo.id, f.alice, Role::Admin),
            invalid(&[("user", codes::IS_OWNER)]),
        ),
        (
            add(repo.id, f.bob, Role::Write),
            Error::conflict(codes::COLLABORATOR_EXISTS),
        ),
        (add(RepoId::new(999), f.bob, Role::Read), Error::NotFound),
    ] {
        assert_eq!(
            collaborators::add_collaborator(f.ctx(), &alice, input.clone()).await,
            Err(error),
            "{input:?}"
        );
    }
    // Neither the owner nor someone without a role is a collaborator; an unknown user is unknown.
    for who in [f.alice, f.admin, carol] {
        assert_eq!(
            collaborators::set_collaborator_role(f.ctx(), &alice, set(repo.id, who, Role::Read)).await,
            Err(Error::conflict(codes::NOT_COLLABORATOR))
        );
        assert_eq!(
            collaborators::remove_collaborator(f.ctx(), &alice, remove(repo.id, who)).await,
            Err(Error::conflict(codes::NOT_COLLABORATOR))
        );
    }
    assert_eq!(
        collaborators::remove_collaborator(f.ctx(), &alice, remove(repo.id, UserId::new(999))).await,
        Err(invalid(&[("user", codes::UNKNOWN)]))
    );
    assert!(f.take_events().is_empty());

    // A disabled collaborator can still be changed and removed.
    let dave = make_user(&f, "dave").await;
    collaborators::add_collaborator(f.ctx(), &alice, add(repo.id, dave, Role::Read))
        .await
        .unwrap();
    users::disable_user(f.ctx(), &Actor::System, dave.into())
        .await
        .unwrap();
    collaborators::set_collaborator_role(f.ctx(), &alice, set(repo.id, dave, Role::Write))
        .await
        .unwrap();
    collaborators::remove_collaborator(f.ctx(), &alice, remove(repo.id, dave))
        .await
        .unwrap();
}

#[tokio::test]
async fn only_admins_of_the_repository_manage_its_collaborators() {
    let f = Fixture::new().await;
    let reader = make_user(&f, "reader").await;
    let writer = make_user(&f, "writer").await;
    let maintainer = make_user(&f, "maintainer").await;
    let newcomer = make_user(&f, "newcomer").await;
    let public = f.create(f.alice, "open", Visibility::Public).await;
    let private = f.create(f.alice, "closed", Visibility::Private).await;
    for repo in [&public, &private] {
        for (who, role) in [
            (reader, Role::Read),
            (writer, Role::Write),
            (maintainer, Role::Admin),
        ] {
            collaborators::add_collaborator(f.ctx(), &Actor::System, add(repo.id, who, role))
                .await
                .unwrap();
        }
    }
    let elsewhere = [RepoId::new(999)];
    // (actor, managing a public repository, managing a private one, listing a public one: the
    // collaborators or the error). The owner's read tokens may list, as reading the settings.
    let three = Ok(3);
    let refused = [
        (
            Actor::Anonymous,
            Error::Unauthenticated,
            Error::NotFound,
            Err(Error::Unauthenticated),
        ),
        (
            user(f.bob, false),
            Error::Forbidden,
            Error::NotFound,
            Err(Error::Forbidden),
        ),
        (
            user(reader, false),
            Error::Forbidden,
            Error::Forbidden,
            Err(Error::Forbidden),
        ),
        (
            user(writer, false),
            Error::Forbidden,
            Error::Forbidden,
            Err(Error::Forbidden),
        ),
        (
            token(f.alice, false, "read:repository", None, false),
            Error::Forbidden,
            Error::Forbidden,
            three.clone(),
        ),
        (
            token(f.alice, false, "write:repository", None, true),
            Error::Forbidden,
            Error::Forbidden,
            three,
        ),
        (
            token(f.alice, false, "write:issue", None, false),
            Error::Forbidden,
            Error::NotFound,
            Err(Error::Forbidden),
        ),
        (
            token(f.alice, false, "all", Some(&elsewhere), false),
            Error::NotFound,
            Error::NotFound,
            Err(Error::NotFound),
        ),
    ];
    for (actor, on_public, on_private, listing) in refused {
        for (repo, error) in [(&public, &on_public), (&private, &on_private)] {
            let result =
                collaborators::add_collaborator(f.ctx(), &actor, add(repo.id, newcomer, Role::Read)).await;
            assert_eq!(result, Err(error.clone()), "{actor:?} {}", repo.name);
            let result =
                collaborators::set_collaborator_role(f.ctx(), &actor, set(repo.id, reader, Role::Admin))
                    .await;
            assert_eq!(result, Err(error.clone()), "{actor:?} {}", repo.name);
            let result = collaborators::remove_collaborator(f.ctx(), &actor, remove(repo.id, writer)).await;
            assert_eq!(result, Err(error.clone()), "{actor:?} {}", repo.name);
        }
        assert_eq!(
            roster(&f, &actor, public.id).await.map(|all| all.len()),
            listing,
            "{actor:?}"
        );
    }
    // The admins of the repository may; a token needs `write:repository` (`read:repository` to list).
    let admins = [
        Actor::System,
        user(f.admin, true),
        user(f.alice, false),
        user(maintainer, false),
        token(f.alice, false, "write:repository", None, false),
        token(maintainer, false, "write:repository", Some(&[private.id]), false),
    ];
    for actor in &admins {
        collaborators::add_collaborator(f.ctx(), actor, add(private.id, newcomer, Role::Read))
            .await
            .unwrap();
        collaborators::set_collaborator_role(f.ctx(), actor, set(private.id, newcomer, Role::Write))
            .await
            .unwrap();
        assert_eq!(roster(&f, actor, private.id).await.unwrap().len(), 4);
        collaborators::remove_collaborator(f.ctx(), actor, remove(private.id, newcomer))
            .await
            .unwrap();
    }
    let lister = token(f.alice, false, "read:repository", None, false);
    assert_eq!(
        collaborators::add_collaborator(f.ctx(), &lister, add(private.id, newcomer, Role::Read)).await,
        Err(Error::Forbidden)
    );
    // Listing needs admin as well, but `read:repository` of an admin is enough.
    let admin_reader = token(maintainer, false, "read:repository", None, false);
    assert_eq!(roster(&f, &admin_reader, private.id).await.unwrap().len(), 3);
}

#[tokio::test]
async fn collaborators_may_leave() {
    let f = Fixture::new().await;
    let carol = make_user(&f, "carol").await;
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    let open = f.create(f.alice, "open", Visibility::Public).await;
    for repo in [&secret, &open] {
        collaborators::add_collaborator(f.ctx(), &Actor::System, add(repo.id, f.bob, Role::Read))
            .await
            .unwrap();
        collaborators::add_collaborator(f.ctx(), &Actor::System, add(repo.id, carol, Role::Admin))
            .await
            .unwrap();
    }
    f.take_events();

    // Bob leaves the private repository and sees nothing of it afterwards.
    collaborators::leave_repository(f.ctx(), &user(f.bob, false), RepoRef::name("alice", "secret"))
        .await
        .unwrap();
    assert!(matches!(
        f.take_events().as_slice(),
        [envelope] if matches!(&envelope.event, Event::CollaboratorRemoved(e)
            if e.user == f.bob && e.role == Role::Read && e.left && e.repository == secret.id)
    ));
    assert_eq!(level(&f, f.bob, secret.id).await, Err(Error::NotFound));
    assert_eq!(
        collaborators::leave_repository(f.ctx(), &user(f.bob, false), secret.id.into()).await,
        Err(Error::NotFound)
    );

    // Leaving needs a role in a repository one may see; the owner has none to leave.
    for (actor, error) in [
        (Actor::Anonymous, Error::Unauthenticated),
        (Actor::System, Error::Forbidden),
        (user(f.alice, false), Error::conflict(codes::NOT_COLLABORATOR)),
        (user(f.admin, true), Error::conflict(codes::NOT_COLLABORATOR)),
        (
            token(carol, false, "read:repository", None, false),
            Error::Forbidden,
        ),
        (
            token(carol, false, "write:repository", None, true),
            Error::Forbidden,
        ),
        (
            token(carol, false, "write:repository", Some(&[secret.id]), false),
            Error::NotFound,
        ),
    ] {
        assert_eq!(
            collaborators::leave_repository(f.ctx(), &actor, open.id.into()).await,
            Err(error),
            "{actor:?}"
        );
    }
    // Carol leaves through a token; an admin collaborator may leave a repository too.
    collaborators::leave_repository(
        f.ctx(),
        &token(carol, false, "write:repository", Some(&[open.id]), false),
        open.id.into(),
    )
    .await
    .unwrap();
    collaborators::leave_repository(f.ctx(), &user(carol, false), secret.id.into())
        .await
        .unwrap();
    assert_eq!(
        roster(&f, &Actor::System, open.id).await.unwrap(),
        [("bob".to_owned(), Role::Read)]
    );
}

#[tokio::test]
async fn collaborator_commands_cost_a_few_queries() {
    let f = Fixture::new().await;
    let carol = make_user(&f, "carol").await;
    let repo = f.create(f.alice, "demo", Visibility::Private).await;
    let maintainer = user(carol, false);
    collaborators::add_collaborator(f.ctx(), &Actor::System, add(repo.id, carol, Role::Admin))
        .await
        .unwrap();

    let (added, queries) = count_queries(collaborators::add_collaborator(
        f.ctx(),
        &maintainer,
        add(repo.id, f.bob, Role::Read),
    ))
    .await;
    let added: Collaborator = added.unwrap();
    assert_eq!(added.role, Role::Read);
    assert!(
        queries <= 5,
        "{queries} queries: repository with grants, user, insert, security log, feed"
    );
    let (changed, queries) = count_queries(collaborators::set_collaborator_role(
        f.ctx(),
        &maintainer,
        set(repo.id, f.bob, Role::Write),
    ))
    .await;
    changed.unwrap();
    assert!(
        queries <= 6,
        "{queries} queries: repository, user, collaborator, update, security log, feed"
    );
    let (listed, queries) = count_queries(collaborators::list_collaborators(
        f.ctx(),
        &maintainer,
        repo.id.into(),
        PageRequest::first(),
    ))
    .await;
    assert_eq!(listed.unwrap().items.len(), 2);
    assert!(queries <= 2, "{queries} queries: repository with grants, page");
    let (left, queries) = count_queries(collaborators::leave_repository(
        f.ctx(),
        &user(f.bob, false),
        repo.id.into(),
    ))
    .await;
    left.unwrap();
    assert!(
        queries <= 5,
        "{queries} queries: repository with grants, role, delete, security log, feed"
    );
}
