//! Organizations (E05.10): the services, the one namespace with users, renames and their redirects, and
//! repositories owned by an organization.

use super::repos::{Fixture, invalid, token, user};
use crate::discovery::{self, OrganizationSearch};
use crate::events::Event;
use crate::instance::{self, UpdateInstanceSettings};
use crate::orgs::{self, CreateOrganization, OrgRef, OrgVisibility, OrganizationQuery, UpdateOrganization};
use crate::repos::{self, CreateRepository, OwnerKind, RepoAccess, RepoRef, Visibility};
use crate::users::{self, CreateUser, UserRef};
use crate::{Actor, Error, PageRequest, UserId, codes};

fn org(name: &str, visibility: OrgVisibility) -> CreateOrganization {
    CreateOrganization {
        name: name.to_owned(),
        visibility,
        ..Default::default()
    }
}

async fn create_org(f: &Fixture, owner: UserId, name: &str, visibility: OrgVisibility) -> UserId {
    orgs::create_organization(f.ctx(), &user(owner, false), org(name, visibility))
        .await
        .unwrap()
        .id
}

async fn create_user(f: &Fixture, name: &str) -> Result<UserId, Error> {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{}@example.com", name.to_ascii_lowercase()),
        ..Default::default()
    };
    users::create_user(f.ctx(), &Actor::System, input)
        .await
        .map(|user| user.id)
}

fn repo_in(owner: &str, name: &str, visibility: Visibility) -> CreateRepository {
    CreateRepository {
        owner: Some(UserRef::Name(owner.to_owned())),
        name: name.to_owned(),
        visibility,
        ..Default::default()
    }
}

#[tokio::test]
async fn create_get_update_and_delete_an_organization() {
    let f = Fixture::new().await;
    let input = CreateOrganization {
        name: "Acme".into(),
        display_name: Some("  Acme Inc.  ".into()),
        description: Some("Tools".into()),
        website: Some("https://acme.example".into()),
        ..Default::default()
    };
    let created = orgs::create_organization(f.ctx(), &user(f.alice, false), input)
        .await
        .unwrap();
    assert_eq!(
        (created.name.as_str(), created.display_name.as_str()),
        ("Acme", "Acme Inc.")
    );
    assert_eq!(created.visibility, OrgVisibility::Public);
    assert!(created.is_owner);
    let events = f.take_events();
    assert!(
        matches!(&events[..], [e] if matches!(&e.event, Event::OrganizationCreated(c) if c.owner == f.alice && c.name == "Acme")),
        "{events:?}"
    );

    let got = orgs::get_organization(f.ctx(), &user(f.bob, false), OrgRef::from("ACME"))
        .await
        .unwrap();
    assert_eq!(got.id, created.id);
    assert!(!got.is_owner);

    // Only owners (and administrators) change it.
    let change = UpdateOrganization {
        description: Some("Better tools".into()),
        ..UpdateOrganization::of(created.id)
    };
    assert_eq!(
        orgs::update_organization(f.ctx(), &user(f.bob, false), change.clone()).await,
        Err(Error::Forbidden)
    );
    let updated = orgs::update_organization(f.ctx(), &user(f.alice, false), change)
        .await
        .unwrap();
    assert_eq!(updated.description, "Better tools");
    let updated = orgs::update_organization(
        f.ctx(),
        &user(f.admin, true),
        UpdateOrganization {
            website: Some(String::new()),
            ..UpdateOrganization::of("acme")
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.website, "");

    // Not while it owns a repository.
    let repo = repos::create_repository(
        f.ctx(),
        &user(f.alice, false),
        repo_in("acme", "hammer", Visibility::Public),
    )
    .await
    .unwrap();
    assert_eq!(
        orgs::delete_organization(f.ctx(), &user(f.alice, false), OrgRef::from("acme")).await,
        Err(Error::conflict(codes::HAS_REPOSITORIES))
    );
    repos::delete_repository(f.ctx(), &user(f.alice, false), RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert_eq!(
        orgs::delete_organization(f.ctx(), &user(f.bob, false), OrgRef::from("acme")).await,
        Err(Error::Forbidden)
    );
    f.take_events();
    orgs::delete_organization(f.ctx(), &user(f.alice, false), OrgRef::from("acme"))
        .await
        .unwrap();
    assert!(matches!(&f.take_events()[..], [e] if matches!(&e.event, Event::OrganizationDeleted(_))));
    assert_eq!(
        orgs::get_organization(f.ctx(), &Actor::System, OrgRef::from(created.id)).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn validation_and_permissions_of_creating() {
    let f = Fixture::new().await;
    let input = CreateOrganization {
        name: "-bad".into(),
        description: Some("d".repeat(256)),
        website: Some("ftp://x".into()),
        ..Default::default()
    };
    assert_eq!(
        orgs::create_organization(f.ctx(), &user(f.alice, false), input).await,
        Err(invalid(&[
            ("name", codes::INVALID),
            ("description", codes::TOO_LONG),
            ("website", codes::INVALID),
        ]))
    );
    assert_eq!(
        orgs::create_organization(f.ctx(), &user(f.alice, false), org("api", OrgVisibility::Public)).await,
        Err(invalid(&[("name", codes::RESERVED)]))
    );
    assert_eq!(
        orgs::create_organization(f.ctx(), &Actor::Anonymous, org("x", OrgVisibility::Public)).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        orgs::create_organization(f.ctx(), &Actor::System, org("x", OrgVisibility::Public)).await,
        Err(invalid(&[("owner", codes::REQUIRED)]))
    );
    let for_bob = CreateOrganization {
        owner: Some(UserRef::Id(f.bob)),
        ..org("bobs", OrgVisibility::Public)
    };
    assert_eq!(
        orgs::create_organization(f.ctx(), &user(f.alice, false), for_bob.clone()).await,
        Err(Error::Forbidden)
    );
    let made = orgs::create_organization(f.ctx(), &Actor::System, for_bob)
        .await
        .unwrap();
    assert!(!made.is_owner);
    assert!(
        orgs::get_organization(f.ctx(), &user(f.bob, false), OrgRef::from("bobs"))
            .await
            .unwrap()
            .is_owner
    );
    let wrong_scope = token(f.alice, false, "write:repository", None, false);
    assert_eq!(
        orgs::create_organization(f.ctx(), &wrong_scope, org("y", OrgVisibility::Public)).await,
        Err(Error::Forbidden)
    );
    let scoped = token(f.alice, false, "write:organization", None, false);
    orgs::create_organization(f.ctx(), &scoped, org("y", OrgVisibility::Public))
        .await
        .unwrap();

    // The instance setting: users may not, administrators still may.
    instance::update_instance_settings(
        f.ctx(),
        &Actor::System,
        UpdateInstanceSettings {
            users_may_create_organizations: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(!f.ctx().instance().users_may_create_organizations);
    assert_eq!(
        orgs::create_organization(f.ctx(), &user(f.alice, false), org("z", OrgVisibility::Public)).await,
        Err(Error::Forbidden)
    );
    orgs::create_organization(f.ctx(), &user(f.admin, true), org("z", OrgVisibility::Public))
        .await
        .unwrap();
}

#[tokio::test]
async fn users_and_organizations_share_one_namespace() {
    let f = Fixture::new().await;
    // An organization cannot take a user's name, in any case.
    for name in ["alice", "ALICE", "Alice"] {
        assert_eq!(
            orgs::create_organization(f.ctx(), &user(f.bob, false), org(name, OrgVisibility::Public)).await,
            Err(Error::conflict(codes::NAME_TAKEN)),
            "{name}"
        );
    }
    // A user cannot take an organization's name, in any case.
    create_org(&f, f.alice, "Shared", OrgVisibility::Private).await;
    for name in ["shared", "SHARED"] {
        assert_eq!(
            create_user(&f, name).await,
            Err(Error::conflict(codes::NAME_TAKEN)),
            "{name}"
        );
    }
    // Nor by renaming, either way.
    let other = create_org(&f, f.alice, "other", OrgVisibility::Public).await;
    assert_eq!(
        orgs::update_organization(
            f.ctx(),
            &user(f.alice, false),
            UpdateOrganization {
                name: Some("BOB".into()),
                ..UpdateOrganization::of(other)
            },
        )
        .await,
        Err(Error::conflict(codes::NAME_TAKEN))
    );
    // Organizations are not users: the user services do not know them.
    assert_eq!(
        users::get_user(f.ctx(), &Actor::System, UserRef::Name("shared".into())).await,
        Err(Error::NotFound)
    );

    // Concurrent attempts on one name: exactly one wins.
    let ctx = f.ctx().clone();
    let alice = user(f.alice, false);
    let (a, b) = tokio::join!(
        orgs::create_organization(&ctx, &alice, org("race", OrgVisibility::Public)),
        users::create_user(
            &ctx,
            &Actor::System,
            CreateUser {
                name: "Race".into(),
                email: "race@example.com".into(),
                ..Default::default()
            }
        ),
    );
    assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
    let lost = a.err().or(b.err()).unwrap();
    assert_eq!(lost, Error::conflict(codes::NAME_TAKEN));
}

#[tokio::test]
async fn a_rename_leaves_a_redirect_until_the_name_is_taken() {
    let f = Fixture::new().await;
    let id = create_org(&f, f.alice, "old", OrgVisibility::Public).await;
    let repo = repos::create_repository(
        f.ctx(),
        &user(f.alice, false),
        repo_in("old", "tool", Visibility::Public),
    )
    .await
    .unwrap();
    assert_eq!(repo.full_name, "old/tool");
    assert_eq!(repo.owner.kind, OwnerKind::Organization);
    f.take_events();
    let renamed = orgs::update_organization(
        f.ctx(),
        &user(f.alice, false),
        UpdateOrganization {
            name: Some("new".into()),
            ..UpdateOrganization::of(id)
        },
    )
    .await
    .unwrap();
    assert_eq!(renamed.name, "new");
    let events = f.take_events();
    assert!(
        matches!(&events[..], [e] if matches!(&e.event, Event::OrganizationUpdated(u) if u.previous_name.as_deref() == Some("old") && u.changed == ["name"])),
        "{events:?}"
    );
    // The old name leads to the organization and its repositories.
    let got = orgs::get_organization(f.ctx(), &Actor::Anonymous, OrgRef::from("OLD"))
        .await
        .unwrap();
    assert_eq!((got.id, got.name.as_str()), (id, "new"));
    let got = repos::get_repository(f.ctx(), &Actor::Anonymous, RepoRef::name("old", "tool"))
        .await
        .unwrap();
    assert_eq!(got.full_name, "new/tool");
    // A user takes the old name: the redirect is gone.
    create_user(&f, "old").await.unwrap();
    assert_eq!(
        orgs::get_organization(f.ctx(), &Actor::Anonymous, OrgRef::from("old")).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        repos::get_repository(f.ctx(), &Actor::Anonymous, RepoRef::name("old", "tool")).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn organization_visibility_hides_it_and_its_repositories() {
    let f = Fixture::new().await;
    create_org(&f, f.alice, "open", OrgVisibility::Public).await;
    create_org(&f, f.alice, "members", OrgVisibility::Limited).await;
    create_org(&f, f.alice, "secret", OrgVisibility::Private).await;
    for owner in ["open", "members", "secret"] {
        repos::create_repository(
            f.ctx(),
            &user(f.alice, false),
            repo_in(owner, "code", Visibility::Public),
        )
        .await
        .unwrap();
    }
    let sees = |actor: Actor, name: &'static str| {
        let ctx = f.ctx().clone();
        async move {
            let org = orgs::get_organization(&ctx, &actor, OrgRef::from(name))
                .await
                .is_ok();
            let repo = repos::get_repository(&ctx, &actor, RepoRef::name(name, "code"))
                .await
                .is_ok();
            assert_eq!(org, repo, "{name}");
            org
        }
    };
    #[rustfmt::skip]
    let expected = [
        ("anonymous", Actor::Anonymous,        [true, false, false]),
        ("bob",       user(f.bob, false),      [true, true, false]),
        ("alice",     user(f.alice, false),    [true, true, true]),
        ("admin",     user(f.admin, true),     [true, true, true]),
        ("system",    Actor::System,           [true, true, true]),
    ];
    for (who, actor, want) in expected {
        let got = [
            sees(actor.clone(), "open").await,
            sees(actor.clone(), "members").await,
            sees(actor.clone(), "secret").await,
        ];
        assert_eq!(got, want, "{who}");
    }
    // Lists and searches show the same.
    let names =
        |page: crate::Page<orgs::Organization>| page.items.into_iter().map(|o| o.name).collect::<Vec<_>>();
    let listed = orgs::list_organizations(
        f.ctx(),
        &user(f.bob, false),
        OrganizationQuery::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(names(listed), ["members", "open"]);
    let found = discovery::search_organizations(
        f.ctx(),
        &Actor::Anonymous,
        OrganizationSearch::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(names(found), ["open"]);
    let mine = orgs::list_organizations(
        f.ctx(),
        &user(f.alice, false),
        OrganizationQuery {
            mine: true,
            ..Default::default()
        },
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(mine.items.len(), 2);
    let next = orgs::list_organizations(
        f.ctx(),
        &user(f.alice, false),
        OrganizationQuery {
            mine: true,
            ..Default::default()
        },
        PageRequest::after(mine.next_cursor.clone().unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(
        names(mine).into_iter().chain(names(next)).collect::<Vec<_>>(),
        ["members", "open", "secret"]
    );
    let repos_seen = repos::list_repositories(
        f.ctx(),
        &Actor::Anonymous,
        Default::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    let full: Vec<_> = repos_seen.items.into_iter().map(|r| r.full_name).collect();
    assert_eq!(full, ["open/code"]);
    let found = discovery::search_organizations(
        f.ctx(),
        &token(f.bob, false, "read:repository", None, false),
        OrganizationSearch::default(),
        PageRequest::first(),
    )
    .await;
    assert_eq!(found.map(|_| ()), Err(Error::Forbidden));
}

#[tokio::test]
async fn owners_create_and_administer_the_organizations_repositories() {
    let f = Fixture::new().await;
    create_org(&f, f.alice, "team", OrgVisibility::Public).await;
    // Bob owns no part of it.
    assert_eq!(
        repos::create_repository(
            f.ctx(),
            &user(f.bob, false),
            repo_in("team", "x", Visibility::Public)
        )
        .await
        .map(|_| ()),
        Err(Error::Forbidden)
    );
    // An organization one may not see is unknown.
    create_org(&f, f.alice, "hidden", OrgVisibility::Private).await;
    assert_eq!(
        repos::create_repository(
            f.ctx(),
            &user(f.bob, false),
            repo_in("hidden", "x", Visibility::Public)
        )
        .await
        .map(|_| ()),
        Err(invalid(&[("owner", codes::UNKNOWN)]))
    );
    let repo = repos::create_repository(
        f.ctx(),
        &user(f.alice, false),
        repo_in("team", "private", Visibility::Private),
    )
    .await
    .unwrap();
    assert_eq!(repo.permission, RepoAccess::Admin);
    assert_eq!(
        repos::get_repository(f.ctx(), &user(f.bob, false), RepoRef::Id(repo.id)).await,
        Err(Error::NotFound)
    );
    // An administrator creates for it; organizations are not collaborators.
    repos::create_repository(
        f.ctx(),
        &user(f.admin, true),
        repo_in("team", "y", Visibility::Public),
    )
    .await
    .unwrap();
    let as_collaborator = crate::collaborators::add_collaborator(
        f.ctx(),
        &user(f.alice, false),
        crate::collaborators::AddCollaborator {
            repo: RepoRef::Id(repo.id),
            user: UserRef::Name("hidden".into()),
            role: repos::Role::Read,
        },
    )
    .await;
    assert_eq!(
        as_collaborator.map(|_| ()),
        Err(invalid(&[("user", codes::UNKNOWN)]))
    );
}
