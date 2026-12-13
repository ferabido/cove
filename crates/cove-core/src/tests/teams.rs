//! Teams (E05.11) and membership (E05.12): the services, what teams grant, the owners team and the last
//! owner, membership visibility, leaving, and the cleanup when a membership ends.

use super::repos::{Fixture, invalid, token, user};
use super::repos_access::{collaborate, make_user};
use crate::events::Event;
use crate::orgs::{self, CreateOrganization, OrgRef, OrgVisibility};
use crate::repos::{
    self, CreateRepository, RepoAccess, RepoRef, Repository, StartTransfer, TransferStarted, Visibility,
};
use crate::teams::{
    self, CreateTeam, OrganizationMemberInput, Role, SetMembershipVisibility, TeamMemberInput, TeamQuery,
    TeamRef, TeamRepositoryInput, TeamUnits, UnitAccess, UpdateTeam,
};
use crate::users::UserRef;
use crate::{Actor, Error, PageRequest, TeamId, UserId, codes};

/// An organization `acme` (owned by alice, of `visibility`) with a public, an internal and a private
/// repository.
struct Org {
    id: UserId,
    repos: [Repository; 3],
}

async fn org(f: &Fixture, visibility: OrgVisibility) -> Org {
    let input = CreateOrganization {
        name: "acme".to_owned(),
        visibility,
        ..Default::default()
    };
    let id = orgs::create_organization(f.ctx(), &user(f.alice, false), input)
        .await
        .unwrap()
        .id;
    let mut repos = Vec::new();
    for visibility in [Visibility::Public, Visibility::Internal, Visibility::Private] {
        let input = CreateRepository {
            owner: Some(UserRef::Name("acme".to_owned())),
            name: format!("{visibility:?}").to_lowercase(),
            visibility,
            ..Default::default()
        };
        repos.push(
            repos::create_repository(f.ctx(), &user(f.alice, false), input)
                .await
                .unwrap(),
        );
    }
    f.take_events();
    Org {
        id,
        repos: repos.try_into().unwrap(),
    }
}

fn alice(f: &Fixture) -> Actor {
    user(f.alice, false)
}

async fn team(f: &Fixture, input: CreateTeam) -> TeamId {
    teams::create_team(f.ctx(), &alice(f), input).await.unwrap().id
}

async fn add(f: &Fixture, team: TeamId, member: UserId) {
    let input = TeamMemberInput {
        team: team.into(),
        user: member.into(),
    };
    teams::add_team_member(f.ctx(), &alice(f), input).await.unwrap();
}

async fn add_repo(f: &Fixture, team: TeamId, repo: &Repository) {
    let input = TeamRepositoryInput {
        team: team.into(),
        repo: RepoRef::Id(repo.id),
    };
    teams::add_team_repository(f.ctx(), &alice(f), input)
        .await
        .unwrap();
}

/// The permission `who` gets on `repo`, or the refusal's code.
async fn level(f: &Fixture, who: UserId, repo: &Repository) -> Result<RepoAccess, Error> {
    repos::get_repository(f.ctx(), &user(who, false), RepoRef::Id(repo.id))
        .await
        .map(|repo| repo.permission)
}

fn owners_team() -> TeamRef {
    TeamRef::Name {
        org: OrgRef::from("acme"),
        name: "Owners".to_owned(),
    }
}

#[tokio::test]
async fn every_organization_has_an_owners_team_that_stays() {
    let f = Fixture::new().await;
    let acme = org(&f, OrgVisibility::Public).await;
    let owners = teams::get_team(f.ctx(), &alice(&f), owners_team()).await.unwrap();
    assert!(owners.is_owners_team && owners.is_member && owners.includes_all_repositories);
    assert!(owners.can_create_repositories);
    assert_eq!((owners.role, owners.organization.id), (Role::Admin, acme.id));
    assert_eq!(owners.units, TeamUnits::all(UnitAccess::Write));

    // Its description changes, nothing else, and it is never deleted.
    let mut change = UpdateTeam::of(owners.id);
    change.description = Some("The owners".to_owned());
    let changed = teams::update_team(f.ctx(), &alice(&f), change).await.unwrap();
    assert_eq!(changed.description, "The owners");
    for change in [
        UpdateTeam {
            name: Some("Bosses".to_owned()),
            ..UpdateTeam::of(owners.id)
        },
        UpdateTeam {
            role: Some(Role::Read),
            ..UpdateTeam::of(owners.id)
        },
        UpdateTeam {
            includes_all_repositories: Some(false),
            ..UpdateTeam::of(owners.id)
        },
    ] {
        assert_eq!(
            teams::update_team(f.ctx(), &alice(&f), change).await,
            Err(Error::conflict(codes::OWNERS_TEAM))
        );
    }
    assert_eq!(
        teams::delete_team(f.ctx(), &alice(&f), owners.id.into()).await,
        Err(Error::conflict(codes::OWNERS_TEAM))
    );
    // Its name is taken in the organization.
    assert_eq!(
        teams::create_team(f.ctx(), &alice(&f), CreateTeam::new("acme", "OWNERS", Role::Read)).await,
        Err(Error::conflict(codes::NAME_TAKEN))
    );
}

#[tokio::test]
async fn creating_validates_and_only_owners_manage_teams() {
    let f = Fixture::new().await;
    org(&f, OrgVisibility::Public).await;
    let carol = make_user(&f, "carol").await;

    let mut bad = CreateTeam::new("acme", "two words", Role::Read);
    bad.units = Some(TeamUnits {
        code: UnitAccess::Write,
        ..TeamUnits::default()
    });
    assert_eq!(
        teams::create_team(f.ctx(), &alice(&f), bad).await,
        Err(invalid(&[("name", codes::INVALID), ("units", codes::INVALID)]))
    );
    f.take_events();
    let mut none = CreateTeam::new("acme", "nothing", Role::Write);
    none.units = Some(TeamUnits::default());
    assert_eq!(
        teams::create_team(f.ctx(), &alice(&f), none).await,
        Err(invalid(&[("units", codes::REQUIRED)]))
    );
    let mut partial_admin = CreateTeam::new("acme", "admins", Role::Admin);
    partial_admin.units = Some(TeamUnits {
        code: UnitAccess::Write,
        ..TeamUnits::default()
    });
    assert_eq!(
        teams::create_team(f.ctx(), &alice(&f), partial_admin).await,
        Err(invalid(&[("units", codes::INVALID)]))
    );

    // A visible organization: a non-owner is refused; a non-member does not see its teams.
    let input = CreateTeam::new("acme", "devs", Role::Write);
    assert_eq!(
        teams::create_team(f.ctx(), &user(f.bob, false), input.clone()).await,
        Err(Error::Forbidden)
    );
    let read_only = token(f.alice, false, "all", None, true);
    assert_eq!(
        teams::create_team(f.ctx(), &read_only, input.clone()).await,
        Err(Error::Forbidden)
    );
    let devs = teams::create_team(f.ctx(), &alice(&f), input).await.unwrap();
    assert_eq!(devs.units, TeamUnits::all(UnitAccess::Write));
    assert!(!devs.is_member);
    let events = f.take_events();
    assert!(
        matches!(&events[..], [e] if matches!(&e.event, Event::TeamCreated(c) if c.team == devs.id)),
        "{events:?}"
    );
    assert_eq!(
        teams::get_team(f.ctx(), &user(f.bob, false), devs.id.into()).await,
        Err(Error::NotFound)
    );
    let query = TeamQuery {
        org: OrgRef::from("acme"),
        mine: false,
    };
    assert_eq!(
        teams::list_teams(f.ctx(), &user(f.bob, false), query.clone(), PageRequest::first()).await,
        Err(Error::Forbidden)
    );
    // An administrator manages it; a member sees the teams but does not change them.
    let input = TeamMemberInput {
        team: devs.id.into(),
        user: UserRef::Name("carol".to_owned()),
    };
    teams::add_team_member(f.ctx(), &user(f.admin, true), input)
        .await
        .unwrap();
    let page = teams::list_teams(
        f.ctx(),
        &user(carol, false),
        query,
        PageRequest::first().with_limit(1),
    )
    .await
    .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].name, "devs");
    assert!(page.items[0].is_member);
    let next = page.next_cursor.unwrap();
    let rest = teams::list_teams(
        f.ctx(),
        &user(carol, false),
        TeamQuery {
            org: OrgRef::from("acme"),
            mine: false,
        },
        PageRequest::after(next),
    )
    .await
    .unwrap();
    assert_eq!(
        rest.items.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["Owners"]
    );
    let mut change = UpdateTeam::of(devs.id);
    change.description = Some("x".to_owned());
    assert_eq!(
        teams::update_team(f.ctx(), &user(carol, false), change).await,
        Err(Error::Forbidden)
    );

    // A new role without units resets them; a rename keeps the team.
    let mut change = UpdateTeam::of(devs.id);
    change.role = Some(Role::Read);
    change.name = Some("readers".to_owned());
    let changed = teams::update_team(f.ctx(), &alice(&f), change).await.unwrap();
    assert_eq!(
        (changed.role, changed.units, changed.name.as_str()),
        (Role::Read, TeamUnits::all(UnitAccess::Read), "readers")
    );
}

#[tokio::test]
async fn teams_grant_levels_per_unit_and_the_highest_wins() {
    let f = Fixture::new().await;
    let acme = org(&f, OrgVisibility::Public).await;
    let [public, internal, private] = &acme.repos;
    let carol = make_user(&f, "carol").await;
    let dave = make_user(&f, "dave").await;
    let erin = make_user(&f, "erin").await;

    // readers: read, every repository; writers: write, the private one only; triage: issues only.
    let mut readers = CreateTeam::new("acme", "readers", Role::Read);
    readers.includes_all_repositories = true;
    let readers = team(&f, readers).await;
    let writers = team(&f, CreateTeam::new("acme", "writers", Role::Write)).await;
    add_repo(&f, writers, private).await;
    let mut triage = CreateTeam::new("acme", "triage", Role::Write);
    triage.units = Some(TeamUnits {
        issues: UnitAccess::Write,
        ..TeamUnits::default()
    });
    let triage = team(&f, triage).await;
    add_repo(&f, triage, private).await;
    add(&f, readers, carol).await;
    add(&f, writers, carol).await;
    add(&f, readers, dave).await;
    add(&f, triage, erin).await;

    // Before: bob is no member and sees what everyone sees.
    assert_eq!(level(&f, f.bob, private).await, Err(Error::NotFound));
    // carol: read everywhere, write where the writers team has it (several teams, the highest wins).
    assert_eq!(level(&f, carol, public).await, Ok(RepoAccess::Read));
    assert_eq!(level(&f, carol, internal).await, Ok(RepoAccess::Read));
    assert_eq!(level(&f, carol, private).await, Ok(RepoAccess::Write));
    assert_eq!(level(&f, dave, private).await, Ok(RepoAccess::Read));
    // erin: the issues of the private repository only; its code is refused, not hidden.
    assert_eq!(level(&f, erin, private).await, Err(Error::Forbidden));
    assert_eq!(level(&f, erin, public).await, Ok(RepoAccess::Read));
    // A collaborator role and a team: the highest wins.
    collaborate(&f, internal.id, dave, crate::repos::Role::Admin).await;
    assert_eq!(level(&f, dave, internal).await, Ok(RepoAccess::Admin));

    // Lists agree: carol and dave list the private one, erin does not.
    for (who, listed) in [(carol, true), (dave, true), (erin, false), (f.bob, false)] {
        let page = repos::list_repositories(
            f.ctx(),
            &user(who, false),
            Default::default(),
            PageRequest::first(),
        )
        .await
        .unwrap();
        assert_eq!(page.items.iter().any(|r| r.id == private.id), listed, "{who:?}");
    }
    // The team's repository list shows what the actor may read of what the team covers.
    let page =
        teams::list_team_repositories(f.ctx(), &user(erin, false), writers.into(), PageRequest::first())
            .await
            .unwrap();
    assert!(page.items.is_empty());
    let page =
        teams::list_team_repositories(f.ctx(), &user(carol, false), writers.into(), PageRequest::first())
            .await
            .unwrap();
    assert_eq!(page.items.iter().map(|r| r.id).collect::<Vec<_>>(), [private.id]);
    let page = teams::list_team_repositories(f.ctx(), &alice(&f), readers.into(), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 3);

    // Removing the repository from the list takes the grant away.
    let input = TeamRepositoryInput {
        team: writers.into(),
        repo: RepoRef::Id(private.id),
    };
    teams::remove_team_repository(f.ctx(), &alice(&f), input.clone())
        .await
        .unwrap();
    assert_eq!(level(&f, carol, private).await, Ok(RepoAccess::Read));
    assert_eq!(
        teams::remove_team_repository(f.ctx(), &alice(&f), input).await,
        Err(Error::conflict(codes::NOT_TEAM_REPOSITORY))
    );
    // A team over every repository has no list; a repository of another owner is refused.
    let input = TeamRepositoryInput {
        team: readers.into(),
        repo: RepoRef::Id(private.id),
    };
    assert_eq!(
        teams::add_team_repository(f.ctx(), &alice(&f), input).await,
        Err(Error::conflict(codes::INCLUDES_ALL_REPOSITORIES))
    );
    let own = f.create(f.alice, "own", Visibility::Public).await;
    let input = TeamRepositoryInput {
        team: writers.into(),
        repo: RepoRef::Id(own.id),
    };
    assert_eq!(
        teams::add_team_repository(f.ctx(), &alice(&f), input).await,
        Err(invalid(&[("repo", codes::UNKNOWN_REPOSITORY)]))
    );
}

#[tokio::test]
async fn teams_may_be_allowed_to_create_repositories() {
    let f = Fixture::new().await;
    org(&f, OrgVisibility::Public).await;
    let carol = make_user(&f, "carol").await;
    let devs = team(&f, CreateTeam::new("acme", "devs", Role::Write)).await;
    add(&f, devs, carol).await;
    let create = |name: &str| CreateRepository {
        owner: Some(UserRef::Name("acme".to_owned())),
        name: name.to_owned(),
        ..Default::default()
    };
    assert_eq!(
        repos::create_repository(f.ctx(), &user(carol, false), create("one"))
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    let mut change = UpdateTeam::of(devs);
    change.can_create_repositories = Some(true);
    teams::update_team(f.ctx(), &alice(&f), change).await.unwrap();
    // She keeps access to what she created: it joins the list of her team.
    let one = repos::create_repository(f.ctx(), &user(carol, false), create("one"))
        .await
        .unwrap();
    assert_eq!(one.permission, RepoAccess::Write);
}

#[tokio::test]
async fn the_last_owner_cannot_go() {
    let f = Fixture::new().await;
    let acme = org(&f, OrgVisibility::Public).await;
    let me = alice(&f);
    let remove = TeamMemberInput {
        team: owners_team(),
        user: f.alice.into(),
    };
    let last = Err(Error::conflict(codes::LAST_OWNER));
    assert_eq!(
        teams::remove_team_member(f.ctx(), &me, remove.clone()).await,
        last
    );
    assert_eq!(teams::leave_team(f.ctx(), &me, owners_team()).await, last);
    assert_eq!(
        teams::leave_organization(f.ctx(), &me, acme.id.into()).await,
        last
    );
    let input = OrganizationMemberInput {
        org: acme.id.into(),
        user: f.alice.into(),
    };
    assert_eq!(
        teams::remove_organization_member(f.ctx(), &user(f.admin, true), input).await,
        last
    );

    // With a second owner the first may leave; then the second is the last.
    add(
        &f,
        teams::get_team(f.ctx(), &me, owners_team()).await.unwrap().id,
        f.bob,
    )
    .await;
    teams::leave_team(f.ctx(), &me, owners_team()).await.unwrap();
    assert_eq!(
        teams::leave_organization(f.ctx(), &user(f.bob, false), acme.id.into()).await,
        last
    );
    // alice no longer owns it.
    assert_eq!(
        teams::create_team(f.ctx(), &me, CreateTeam::new("acme", "x", Role::Read)).await,
        Err(Error::Forbidden)
    );
    let page =
        teams::list_organization_members(f.ctx(), &user(f.bob, false), acme.id.into(), PageRequest::first())
            .await
            .unwrap();
    let members: Vec<_> = page.items.iter().map(|m| (m.name.as_str(), m.is_owner)).collect();
    assert_eq!(members, [("bob", true)]);
}

#[tokio::test]
async fn adding_and_removing_members() {
    let f = Fixture::new().await;
    org(&f, OrgVisibility::Private).await;
    let carol = make_user(&f, "carol").await;
    let devs = team(&f, CreateTeam::new("acme", "devs", Role::Write)).await;
    let input = |user: UserRef| TeamMemberInput {
        team: devs.into(),
        user,
    };

    assert_eq!(
        teams::add_team_member(f.ctx(), &alice(&f), input(UserRef::Name("nobody".to_owned()))).await,
        Err(invalid(&[("user", codes::UNKNOWN)]))
    );
    // An organization is never a member.
    assert_eq!(
        teams::add_team_member(f.ctx(), &alice(&f), input(UserRef::Name("acme".to_owned()))).await,
        Err(invalid(&[("user", codes::UNKNOWN)]))
    );
    // A private organization: carol does not see it before, does after.
    assert_eq!(
        orgs::get_organization(f.ctx(), &user(carol, false), OrgRef::from("acme"))
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    let added = teams::add_team_member(f.ctx(), &alice(&f), input(carol.into()))
        .await
        .unwrap();
    assert_eq!((added.id, added.name.as_str()), (carol, "carol"));
    assert_eq!(
        teams::add_team_member(f.ctx(), &alice(&f), input(carol.into()))
            .await
            .map(|_| ()),
        Err(Error::conflict(codes::TEAM_MEMBER_EXISTS))
    );
    orgs::get_organization(f.ctx(), &user(carol, false), OrgRef::from("acme"))
        .await
        .unwrap();
    let members = teams::list_team_members(f.ctx(), &user(carol, false), devs.into(), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(members.items.iter().map(|m| m.id).collect::<Vec<_>>(), [carol]);
    f.take_events();

    // Removing her from her only team ends her membership.
    teams::remove_team_member(f.ctx(), &alice(&f), input(carol.into()))
        .await
        .unwrap();
    let events = f.take_events();
    assert!(
        matches!(&events[..], [a, b]
            if matches!(&a.event, Event::TeamMemberRemoved(r) if r.user == carol && !r.left)
            && matches!(&b.event, Event::OrganizationMemberRemoved(r) if r.user == carol && !r.left)),
        "{events:?}"
    );
    assert_eq!(
        orgs::get_organization(f.ctx(), &user(carol, false), OrgRef::from("acme"))
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    assert_eq!(
        teams::remove_team_member(f.ctx(), &alice(&f), input(carol.into())).await,
        Err(Error::conflict(codes::NOT_TEAM_MEMBER))
    );
}

#[tokio::test]
async fn leaving_and_removal_clean_up_team_grants_and_keep_collaborators() {
    let f = Fixture::new().await;
    let acme = org(&f, OrgVisibility::Public).await;
    let private = &acme.repos[2];
    let carol = make_user(&f, "carol").await;
    let mut all = CreateTeam::new("acme", "all", Role::Write);
    all.includes_all_repositories = true;
    let all = team(&f, all).await;
    let other = team(&f, CreateTeam::new("acme", "other", Role::Read)).await;
    add(&f, all, carol).await;
    add(&f, other, carol).await;
    collaborate(&f, acme.repos[1].id, carol, crate::repos::Role::Admin).await;
    assert_eq!(level(&f, carol, private).await, Ok(RepoAccess::Write));
    f.take_events();

    // Leaving one team keeps the membership.
    teams::leave_team(f.ctx(), &user(carol, false), other.into())
        .await
        .unwrap();
    let events = f.take_events();
    assert!(
        matches!(&events[..], [e] if matches!(&e.event, Event::TeamMemberRemoved(r) if r.left)),
        "{events:?}"
    );
    // Leaving the organization takes her out of every team; the collaborator role stays.
    add(&f, other, carol).await;
    f.take_events();
    teams::leave_organization(f.ctx(), &user(carol, false), acme.id.into())
        .await
        .unwrap();
    let events = f.take_events();
    let kinds: Vec<_> = events.iter().map(|e| e.event.kind()).collect();
    assert_eq!(
        kinds,
        [
            "team.member_removed",
            "team.member_removed",
            "organization.member_removed"
        ]
    );
    assert_eq!(level(&f, carol, private).await, Err(Error::NotFound));
    assert_eq!(level(&f, carol, &acme.repos[1]).await, Ok(RepoAccess::Admin));
    assert_eq!(
        teams::leave_organization(f.ctx(), &user(carol, false), acme.id.into()).await,
        Err(Error::conflict(codes::NOT_MEMBER))
    );
    // `System` is nobody's member.
    assert_eq!(
        teams::leave_organization(f.ctx(), &Actor::System, acme.id.into()).await,
        Err(Error::Forbidden)
    );

    // Removal by an owner; only owners remove.
    add(&f, all, carol).await;
    let input = OrganizationMemberInput {
        org: acme.id.into(),
        user: carol.into(),
    };
    assert_eq!(
        teams::remove_organization_member(f.ctx(), &user(carol, false), input.clone()).await,
        Err(Error::Forbidden)
    );
    teams::remove_organization_member(f.ctx(), &alice(&f), input)
        .await
        .unwrap();
    assert_eq!(level(&f, carol, private).await, Err(Error::NotFound));

    // Deleting a team ends the membership of those in no other team.
    add(&f, all, carol).await;
    f.take_events();
    teams::delete_team(f.ctx(), &alice(&f), all.into()).await.unwrap();
    let kinds: Vec<_> = f.take_events().iter().map(|e| e.event.kind()).collect();
    assert_eq!(kinds, ["team.deleted", "organization.member_removed"]);
    assert_eq!(level(&f, carol, private).await, Err(Error::NotFound));
}

#[tokio::test]
async fn membership_is_concealed_until_the_member_makes_it_public() {
    let f = Fixture::new().await;
    let acme = org(&f, OrgVisibility::Public).await;
    let carol = make_user(&f, "carol").await;
    let devs = team(&f, CreateTeam::new("acme", "devs", Role::Read)).await;
    add(&f, devs, carol).await;
    let names = |actor: Actor| {
        let f = &f;
        async move {
            teams::list_organization_members(f.ctx(), &actor, OrgRef::from("acme"), PageRequest::first())
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|m| m.name)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(names(user(carol, false)).await, ["alice", "carol"]);
    assert_eq!(names(user(f.admin, true)).await, ["alice", "carol"]);
    assert!(names(user(f.bob, false)).await.is_empty());
    assert!(names(Actor::Anonymous).await.is_empty());

    let set = |user: Option<UserId>, public| SetMembershipVisibility {
        org: acme.id.into(),
        user: user.map(UserRef::from),
        public,
    };
    // Only she publishes hers; an owner may conceal it again; an outsider neither.
    assert_eq!(
        teams::set_membership_visibility(f.ctx(), &alice(&f), set(Some(carol), true)).await,
        Err(Error::Forbidden)
    );
    teams::set_membership_visibility(f.ctx(), &user(carol, false), set(None, true))
        .await
        .unwrap();
    assert_eq!(names(user(f.bob, false)).await, ["carol"]);
    assert_eq!(names(Actor::Anonymous).await, ["carol"]);
    assert_eq!(
        teams::set_membership_visibility(f.ctx(), &user(f.bob, false), set(Some(carol), false)).await,
        Err(Error::Forbidden)
    );
    teams::set_membership_visibility(f.ctx(), &alice(&f), set(Some(carol), false))
        .await
        .unwrap();
    assert!(names(user(f.bob, false)).await.is_empty());
    assert_eq!(
        teams::set_membership_visibility(f.ctx(), &user(f.bob, false), set(None, true)).await,
        Err(Error::conflict(codes::NOT_MEMBER))
    );
}

#[tokio::test]
async fn a_transferred_repository_leaves_the_team_lists() {
    let f = Fixture::new().await;
    let acme = org(&f, OrgVisibility::Public).await;
    let private = &acme.repos[2];
    let carol = make_user(&f, "carol").await;
    let devs = team(&f, CreateTeam::new("acme", "devs", Role::Write)).await;
    add_repo(&f, devs, private).await;
    add(&f, devs, carol).await;
    assert_eq!(level(&f, carol, private).await, Ok(RepoAccess::Write));
    let input = StartTransfer {
        repo: RepoRef::Id(private.id),
        new_owner: f.alice.into(),
    };
    let started = repos::start_transfer(f.ctx(), &alice(&f), input).await.unwrap();
    assert!(matches!(started, TransferStarted::Completed { .. }));
    assert_eq!(level(&f, carol, private).await, Err(Error::NotFound));
    let page = teams::list_team_repositories(f.ctx(), &alice(&f), devs.into(), PageRequest::first())
        .await
        .unwrap();
    assert!(page.items.is_empty());
}

#[tokio::test]
async fn issue_lists_across_repositories_honour_team_grants() {
    use crate::issues::{self, CreateIssue, IssueQuery};
    let f = Fixture::new().await;
    let acme = org(&f, OrgVisibility::Private).await;
    let private = &acme.repos[2];
    let carol = make_user(&f, "carol").await; // in a team with every unit
    let dave = make_user(&f, "dave").await; // in a team with issues only, no code
    let erin = make_user(&f, "erin").await; // in a team without issues access
    let mallory = make_user(&f, "mallory").await; // not a member
    let input = CreateIssue {
        repo: private.id.into(),
        title: "secret".to_owned(),
        body: String::new(),
    };
    issues::create_issue(f.ctx(), &alice(&f), input).await.unwrap();

    let all = team(&f, CreateTeam::new("acme", "all", Role::Read)).await;
    let issues_only = team(
        &f,
        CreateTeam {
            units: Some(TeamUnits {
                issues: UnitAccess::Read,
                ..TeamUnits::default()
            }),
            ..CreateTeam::new("acme", "triage", Role::Read)
        },
    )
    .await;
    let code_only = team(
        &f,
        CreateTeam {
            units: Some(TeamUnits {
                code: UnitAccess::Read,
                ..TeamUnits::default()
            }),
            ..CreateTeam::new("acme", "readers", Role::Read)
        },
    )
    .await;
    for (team, member) in [(all, carol), (issues_only, dave), (code_only, erin)] {
        add_repo(&f, team, private).await;
        add(&f, team, member).await;
    }

    let seen = |who: UserId| {
        let f = &f;
        async move {
            issues::list_issues(
                f.ctx(),
                &user(who, false),
                IssueQuery::default(),
                PageRequest::first(),
            )
            .await
            .unwrap()
            .items
            .len()
        }
    };
    assert_eq!(seen(carol).await, 1);
    assert_eq!(seen(dave).await, 1);
    assert_eq!(seen(erin).await, 0);
    assert_eq!(seen(mallory).await, 0);
}
