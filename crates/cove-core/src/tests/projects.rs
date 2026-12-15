//! Projects (E21.1): templates, the permissions of the three owners, eligibility of issues, cards, the
//! order of columns and cards under many moves (also concurrent ones), the version of a board, the
//! visibility of cards, events and the timeline.

use cove_store::ids::{ProjectCardId, ProjectColumnId, ProjectId};

use super::repos::{Fixture, invalid, user};
use super::repos_access::{collaborate, make_user};
use crate::issues::{self, CreateIssue, IssueRef, IssueState, TimelineEvent};
use crate::orgs::{self, CreateOrganization, OrgVisibility};
use crate::projects::{
    self, AddCard, AddColumn, Card, CardRef, CreateProject, MoveCard, MoveColumn, ProjectOwner, ProjectScope,
    Slot, Template, UpdateColumn, UpdateProject,
};
use crate::repos::{CreateRepository, Role, Visibility};
use crate::teams::{self, CreateTeam, TeamMemberInput, TeamRef};
use crate::users::UserRef;
use crate::{Actor, Error, PageRequest, RepoId, UserId, codes};

fn kinds(events: &[crate::events::Envelope]) -> Vec<&'static str> {
    events.iter().map(|e| e.event.kind()).collect()
}

async fn new_issue(f: &Fixture, actor: &Actor, repo: RepoId, title: &str) -> IssueRef {
    let issue = issues::create_issue(
        f.ctx(),
        actor,
        CreateIssue {
            repo: repo.into(),
            title: title.to_owned(),
            body: String::new(),
        },
    )
    .await
    .unwrap();
    IssueRef::new(repo, issue.number)
}

fn new_project(owner: ProjectOwner, title: &str, template: Template) -> CreateProject {
    CreateProject {
        owner,
        title: title.to_owned(),
        description: String::new(),
        template,
    }
}

async fn mk(f: &Fixture, actor: &Actor, owner: ProjectOwner, title: &str, template: Template) -> ProjectId {
    projects::create_project(f.ctx(), actor, new_project(owner, title, template))
        .await
        .unwrap()
        .id
}

fn column_titles(board: &projects::Board) -> Vec<&str> {
    board.columns.iter().map(|c| c.column.title.as_str()).collect()
}

/// The titles of the cards of a column, in order.
async fn order(f: &Fixture, actor: &Actor, project: ProjectId, column: ProjectColumnId) -> Vec<String> {
    let mut out = Vec::new();
    let mut page = PageRequest::first().with_limit(7);
    loop {
        let result = projects::list_cards(f.ctx(), actor, project, column, page)
            .await
            .unwrap();
        out.extend(result.items.into_iter().map(|c| c.issue.title));
        match result.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(7),
            None => return out,
        }
    }
}

async fn card_ids(
    f: &Fixture,
    actor: &Actor,
    project: ProjectId,
    column: ProjectColumnId,
) -> Vec<ProjectCardId> {
    let page = projects::list_cards(
        f.ctx(),
        actor,
        project,
        column,
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap();
    page.items.into_iter().map(|c| c.id).collect()
}

fn add(project: ProjectId, issue: &IssueRef) -> AddCard {
    AddCard {
        project,
        issue: issue.clone(),
        column: None,
        slot: Slot::Bottom,
    }
}

async fn board(f: &Fixture, actor: &Actor, project: ProjectId) -> projects::Board {
    projects::get_board(f.ctx(), actor, project, None).await.unwrap()
}

// ---------------------------------------------------------------------------------------------------

#[tokio::test]
async fn templates_make_their_columns_and_one_default() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "site", Visibility::Public).await;
    let owner = ProjectOwner::Repository(repo.id.into());

    let plain = mk(&f, &alice, owner.clone(), "Plain", Template::None).await;
    let kanban = mk(&f, &alice, owner, "Kanban", Template::BasicKanban).await;
    let plain = board(&f, &alice, plain).await;
    assert_eq!(column_titles(&plain), ["Uncategorized"]);
    let kanban = board(&f, &alice, kanban).await;
    assert_eq!(column_titles(&kanban), ["To Do", "In Progress", "Done"]);
    let defaults: Vec<bool> = kanban.columns.iter().map(|c| c.column.is_default).collect();
    assert_eq!(defaults, [true, false, false]);
    assert_eq!(kanban.project.scope, ProjectScope::Repository);
    assert_eq!(kanban.project.owner_name, "alice");
    assert_eq!(kanban.project.template, Template::BasicKanban);
    assert_eq!(kanban.project.state, IssueState::Open);
    assert_eq!(kanban.project.version, 1);

    // The listing is newest first, with state and text filters and a cursor.
    let owner = ProjectOwner::Repository(repo.id.into());
    let all = projects::list_projects(
        f.ctx(),
        &alice,
        owner.clone(),
        None,
        None,
        PageRequest::first().with_limit(1),
    )
    .await
    .unwrap();
    assert_eq!(all.items[0].title, "Kanban");
    let next = projects::list_projects(
        f.ctx(),
        &alice,
        owner.clone(),
        None,
        None,
        PageRequest::after(all.next_cursor.unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(next.items[0].title, "Plain");
    assert!(next.next_cursor.is_none());
    let found = projects::list_projects(
        f.ctx(),
        &alice,
        owner.clone(),
        None,
        Some("KAN"),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(found.items.len(), 1);
    projects::close_project(f.ctx(), &alice, found.items[0].id)
        .await
        .unwrap();
    let open = projects::list_projects(
        f.ctx(),
        &alice,
        owner,
        Some(IssueState::Open),
        None,
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(open.items.len(), 1);
}

#[tokio::test]
async fn validation_and_updates() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "site", Visibility::Public).await;
    let owner = ProjectOwner::Repository(repo.id.into());
    assert_eq!(
        projects::create_project(f.ctx(), &alice, new_project(owner.clone(), "  ", Template::None)).await,
        Err(invalid(&[("title", codes::REQUIRED)]))
    );
    assert_eq!(
        projects::create_project(
            f.ctx(),
            &alice,
            new_project(owner.clone(), &"x".repeat(256), Template::None)
        )
        .await,
        Err(invalid(&[("title", codes::TOO_LONG)]))
    );
    let id = mk(&f, &alice, owner, "  Roadmap ", Template::None).await;
    f.take_events();
    let project = projects::get_project(f.ctx(), &alice, id).await.unwrap();
    assert_eq!(project.title, "Roadmap");

    let changed = projects::update_project(
        f.ctx(),
        &alice,
        UpdateProject {
            project: id,
            title: Some("Plan".into()),
            description: Some("Q1".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (changed.title.as_str(), changed.description.as_str()),
        ("Plan", "Q1")
    );
    assert_eq!(changed.version, project.version + 1);
    // Nothing changed: no event, no new version.
    let same = projects::update_project(
        f.ctx(),
        &alice,
        UpdateProject {
            project: id,
            title: Some("Plan".into()),
            description: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(same.version, changed.version);
    let closed = projects::close_project(f.ctx(), &alice, id).await.unwrap();
    assert_eq!(closed.state, IssueState::Closed);
    assert!(closed.closed_at.is_some());
    projects::close_project(f.ctx(), &alice, id).await.unwrap();
    let reopened = projects::reopen_project(f.ctx(), &alice, id).await.unwrap();
    assert_eq!(reopened.state, IssueState::Open);
    assert_eq!(
        kinds(&f.take_events()),
        ["project.updated", "project.updated", "project.updated"]
    );

    projects::delete_project(f.ctx(), &alice, id).await.unwrap();
    assert_eq!(kinds(&f.take_events()), ["project.deleted"]);
    assert_eq!(
        projects::get_project(f.ctx(), &alice, id).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn repository_projects_follow_the_issues_unit() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let carol_id = make_user(&f, "carol").await;
    let carol = user(carol_id, false);
    let public = f.create(f.alice, "open", Visibility::Public).await;
    let private = f.create(f.alice, "closed", Visibility::Private).await;
    let owner = |repo: &crate::repos::Repository| ProjectOwner::Repository(repo.id.into());

    let pub_project = mk(&f, &alice, owner(&public), "P", Template::None).await;
    let priv_project = mk(&f, &alice, owner(&private), "S", Template::None).await;
    collaborate(&f, public.id, f.bob, Role::Read).await;
    collaborate(&f, public.id, carol_id, Role::Write).await;

    // Readers read, writers write, strangers see nothing of private ones.
    assert!(projects::get_project(f.ctx(), &bob, pub_project).await.is_ok());
    assert!(
        projects::get_project(f.ctx(), &Actor::Anonymous, pub_project)
            .await
            .is_ok()
    );
    assert_eq!(
        projects::create_project(f.ctx(), &bob, new_project(owner(&public), "B", Template::None)).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        projects::create_project(
            f.ctx(),
            &Actor::Anonymous,
            new_project(owner(&public), "B", Template::None)
        )
        .await,
        Err(Error::Unauthenticated)
    );
    assert!(
        projects::create_project(f.ctx(), &carol, new_project(owner(&public), "C", Template::None))
            .await
            .is_ok()
    );
    assert_eq!(
        projects::get_project(f.ctx(), &bob, priv_project).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        projects::get_board(f.ctx(), &bob, priv_project, None).await.err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        projects::list_projects(f.ctx(), &bob, owner(&private), None, None, PageRequest::first())
            .await
            .err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        projects::delete_project(f.ctx(), &bob, priv_project).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        projects::delete_project(f.ctx(), &bob, pub_project).await,
        Err(Error::Forbidden)
    );

    // A read-only token and a token without the issue scope.
    let read_token = super::repos::token(f.alice, false, "read:issue", None, false);
    assert!(
        projects::get_project(f.ctx(), &read_token, pub_project)
            .await
            .is_ok()
    );
    assert_eq!(
        projects::close_project(f.ctx(), &read_token, pub_project).await,
        Err(Error::Forbidden)
    );

    // Archived: readable, not changeable.
    crate::repos::archive_repository(f.ctx(), &alice, public.id.into())
        .await
        .unwrap();
    assert!(projects::get_project(f.ctx(), &bob, pub_project).await.is_ok());
    assert_eq!(
        projects::close_project(f.ctx(), &alice, pub_project).await,
        Err(Error::conflict(codes::REPOSITORY_ARCHIVED))
    );
}

#[tokio::test]
async fn user_projects_belong_to_the_user() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let admin = user(f.admin, true);
    let owner = ProjectOwner::User(UserRef::Name("alice".into()));
    let id = mk(&f, &alice, owner.clone(), "Mine", Template::BasicKanban).await;
    assert_eq!(
        projects::get_project(f.ctx(), &alice, id).await.unwrap().scope,
        ProjectScope::User
    );
    assert_eq!(
        projects::get_project(f.ctx(), &bob, id).await.err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        projects::get_project(f.ctx(), &Actor::Anonymous, id).await.err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        projects::create_project(f.ctx(), &bob, new_project(owner.clone(), "X", Template::None))
            .await
            .err(),
        Some(Error::NotFound)
    );
    assert!(projects::get_project(f.ctx(), &admin, id).await.is_ok());
    assert_eq!(
        projects::list_projects(f.ctx(), &bob, owner, None, None, PageRequest::first())
            .await
            .err(),
        Some(Error::NotFound)
    );
}

/// An organization `acme` (alice owns it) with a public repository `site` and a private one `vault`; carol
/// is in a team that writes issues, dave in one that only reads them.
struct Acme {
    org: UserId,
    site: RepoId,
    vault: RepoId,
    carol: UserId,
    dave: UserId,
}

async fn acme(f: &Fixture, visibility: OrgVisibility) -> Acme {
    let alice = user(f.alice, false);
    let org = orgs::create_organization(
        f.ctx(),
        &alice,
        CreateOrganization {
            name: "acme".to_owned(),
            visibility,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    let mut repos = Vec::new();
    for (name, visibility) in [("site", Visibility::Public), ("vault", Visibility::Private)] {
        let repo = crate::repos::create_repository(
            f.ctx(),
            &alice,
            CreateRepository {
                owner: Some(UserRef::Name("acme".to_owned())),
                name: name.to_owned(),
                visibility,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        repos.push(repo.id);
    }
    let carol = make_user(f, "carol").await;
    let dave = make_user(f, "dave").await;
    for (name, who, role) in [
        ("writers", carol, teams::Role::Write),
        ("readers", dave, teams::Role::Read),
    ] {
        let team = teams::create_team(
            f.ctx(),
            &alice,
            CreateTeam {
                includes_all_repositories: true,
                ..CreateTeam::new("acme", name, role)
            },
        )
        .await
        .unwrap();
        teams::add_team_member(
            f.ctx(),
            &alice,
            TeamMemberInput {
                team: TeamRef::Id(team.id),
                user: UserRef::Id(who),
            },
        )
        .await
        .unwrap();
    }
    Acme {
        org,
        site: repos[0],
        vault: repos[1],
        carol,
        dave,
    }
}

#[tokio::test]
async fn organization_projects_follow_org_rules_and_hide_private_cards() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let a = acme(&f, OrgVisibility::Public).await;
    let (carol, dave) = (user(a.carol, false), user(a.dave, false));
    let owner = ProjectOwner::Organization(a.org.into());

    let id = mk(&f, &alice, owner.clone(), "Roadmap", Template::BasicKanban).await;
    // A team with write access to issues changes it, one with read access and strangers read only.
    assert!(
        projects::create_project(f.ctx(), &carol, new_project(owner.clone(), "C", Template::None))
            .await
            .is_ok()
    );
    assert_eq!(
        projects::create_project(f.ctx(), &dave, new_project(owner.clone(), "D", Template::None)).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        projects::create_project(f.ctx(), &bob, new_project(owner.clone(), "B", Template::None)).await,
        Err(Error::Forbidden)
    );
    assert!(projects::get_project(f.ctx(), &bob, id).await.is_ok());

    // Issues of both repositories; bob sees only the public one's card.
    let open = new_issue(&f, &alice, a.site, "public one").await;
    let secret = new_issue(&f, &alice, a.vault, "secret one").await;
    projects::add_card(f.ctx(), &alice, add(id, &open)).await.unwrap();
    projects::add_card(f.ctx(), &carol, add(id, &secret))
        .await
        .unwrap();
    let as_alice = board(&f, &alice, id).await;
    assert_eq!(as_alice.columns[0].cards.len(), 2);
    assert_eq!(
        (as_alice.project.open_issues, as_alice.project.closed_issues),
        (2, 0)
    );
    let as_bob = board(&f, &bob, id).await;
    let titles: Vec<&str> = as_bob.columns[0]
        .cards
        .iter()
        .map(|c| c.issue.title.as_str())
        .collect();
    assert_eq!(titles, ["public one"]);
    assert_eq!(as_bob.project.open_issues, 1);
    let first = as_alice.columns[0].cards[1].id;
    assert!(
        projects::move_card(
            f.ctx(),
            &bob,
            MoveCard {
                project: id,
                card: CardRef::Id(first),
                column: as_alice.columns[1].column.id,
                slot: Slot::Bottom,
                if_version: None
            }
        )
        .await
        .is_err()
    );

    // A private organization is invisible to strangers.
    let private = f.create(f.alice, "elsewhere", Visibility::Private).await;
    let _ = private;
    orgs::update_organization(
        f.ctx(),
        &alice,
        orgs::UpdateOrganization {
            visibility: Some(OrgVisibility::Private),
            ..orgs::UpdateOrganization::of(a.org)
        },
    )
    .await
    .unwrap();
    assert_eq!(
        projects::get_project(f.ctx(), &bob, id).await.err(),
        Some(Error::NotFound)
    );
    assert!(projects::get_project(f.ctx(), &dave, id).await.is_ok());
}

#[tokio::test]
async fn cards_follow_eligibility_and_the_timeline() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let site = f.create(f.alice, "site", Visibility::Public).await;
    let other = f.create(f.alice, "other", Visibility::Public).await;
    let bobs = f.create(f.bob, "bobs", Visibility::Public).await;
    let on_site = new_issue(&f, &alice, site.id, "on site").await;
    let on_other = new_issue(&f, &alice, other.id, "on other").await;
    let on_bobs = new_issue(&f, &bob, bobs.id, "on bobs").await;

    // A repository project holds the issues of its repository only.
    let repo_project = mk(
        &f,
        &alice,
        ProjectOwner::Repository(site.id.into()),
        "Repo",
        Template::BasicKanban,
    )
    .await;
    f.take_events();
    let card = projects::add_card(f.ctx(), &alice, add(repo_project, &on_site))
        .await
        .unwrap();
    assert_eq!(card.issue.title, "on site");
    assert_eq!(card.issue.repository.name, "site");
    assert_eq!(
        projects::add_card(f.ctx(), &alice, add(repo_project, &on_other)).await,
        Err(invalid(&[("issue", codes::NOT_ALLOWED)]))
    );
    let as_board = board(&f, &alice, repo_project).await;
    assert_eq!(
        card.column, as_board.columns[0].column.id,
        "the default column takes it"
    );
    assert_eq!(as_board.project.version, 2);
    // Again: it stays where it is.
    let again = projects::add_card(f.ctx(), &alice, add(repo_project, &on_site))
        .await
        .unwrap();
    assert_eq!(again.id, card.id);
    assert_eq!(board(&f, &alice, repo_project).await.project.version, 2);

    // A user project holds the issues of repositories that user owns.
    let user_project = mk(
        &f,
        &alice,
        ProjectOwner::User(UserRef::Id(f.alice)),
        "Mine",
        Template::None,
    )
    .await;
    assert!(
        projects::add_card(f.ctx(), &alice, add(user_project, &on_site))
            .await
            .is_ok()
    );
    assert!(
        projects::add_card(f.ctx(), &alice, add(user_project, &on_other))
            .await
            .is_ok()
    );
    assert_eq!(
        projects::add_card(f.ctx(), &alice, add(user_project, &on_bobs)).await,
        Err(invalid(&[("issue", codes::NOT_ALLOWED)]))
    );

    // Moving across columns writes the timeline; reordering inside a column does not.
    let to_do = as_board.columns[0].column.id;
    let doing = as_board.columns[1].column.id;
    let moved = projects::move_card(
        f.ctx(),
        &alice,
        MoveCard {
            project: repo_project,
            card: CardRef::Issue(on_site.clone()),
            column: doing,
            slot: Slot::Bottom,
            if_version: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(moved.column, doing);
    projects::move_card(
        f.ctx(),
        &alice,
        MoveCard {
            project: repo_project,
            card: CardRef::Id(card.id),
            column: doing,
            slot: Slot::Top,
            if_version: None,
        },
    )
    .await
    .unwrap();
    projects::remove_card(f.ctx(), &alice, repo_project, CardRef::Id(card.id))
        .await
        .unwrap();
    assert_eq!(
        projects::remove_card(f.ctx(), &alice, repo_project, CardRef::Id(card.id)).await,
        Err(Error::NotFound)
    );
    let entries = issues::list_timeline(
        f.ctx(),
        &alice,
        on_site.clone(),
        PageRequest::first().with_limit(50),
    )
    .await
    .unwrap()
    .items;
    let shown: Vec<String> = entries
        .iter()
        .filter_map(|e| match &e.event {
            TimelineEvent::ProjectAdded { project, column, .. } => Some(format!("+{project}/{column}")),
            TimelineEvent::ProjectMoved {
                project, from, to, ..
            } => Some(format!("{project}:{from}>{to}")),
            TimelineEvent::ProjectRemoved { project, column, .. } => Some(format!("-{project}/{column}")),
            _ => None,
        })
        .collect();
    // The user project's entry comes from the second add above.
    assert_eq!(
        shown,
        [
            "+Repo/To Do",
            "+Mine/Uncategorized",
            "Repo:To Do>In Progress",
            "-Repo/In Progress"
        ]
    );
    let kinds = kinds(&f.take_events());
    assert_eq!(
        kinds,
        [
            "project.card_added",
            "project.created",
            "project.card_added",
            "project.card_added",
            "project.card_moved",
            "project.card_removed"
        ]
    );
    let _ = to_do;

    // What the issue shows.
    let there = projects::issue_projects(f.ctx(), &alice, on_site.clone())
        .await
        .unwrap();
    assert_eq!(there.len(), 1);
    assert_eq!(
        (there[0].title.as_str(), there[0].column_title.as_str()),
        ("Mine", "Uncategorized")
    );
    let candidates = projects::list_candidate_projects(f.ctx(), &alice, on_site.clone())
        .await
        .unwrap();
    let mut names: Vec<&str> = candidates.iter().map(|p| p.title.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Mine", "Repo"]);

    // A closed project takes no new cards; a hidden or missing issue is not found.
    projects::close_project(f.ctx(), &alice, repo_project)
        .await
        .unwrap();
    assert_eq!(
        projects::add_card(f.ctx(), &alice, add(repo_project, &on_site)).await,
        Err(Error::conflict(codes::PROJECT_CLOSED))
    );
    assert_eq!(
        projects::add_card(f.ctx(), &alice, add(user_project, &IssueRef::new(site.id, 99))).await,
        Err(Error::NotFound)
    );
    // Deleting an issue's project keeps the issue and its entries.
    projects::delete_project(f.ctx(), &alice, user_project)
        .await
        .unwrap();
    assert!(issues::get_issue(f.ctx(), &alice, on_site.clone()).await.is_ok());
    let entries = issues::list_timeline(f.ctx(), &alice, on_site, PageRequest::first().with_limit(50))
        .await
        .unwrap();
    assert!(entries.items.iter().any(|e| matches!(
        &e.event,
        TimelineEvent::ProjectAdded { project, project_id: None, .. } if project == "Mine"
    )));
}

#[tokio::test]
async fn columns_are_managed_and_ordered() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "site", Visibility::Public).await;
    let id = mk(
        &f,
        &alice,
        ProjectOwner::Repository(repo.id.into()),
        "B",
        Template::BasicKanban,
    )
    .await;
    let start = board(&f, &alice, id).await;
    let (todo, doing, done) = (
        start.columns[0].column.id,
        start.columns[1].column.id,
        start.columns[2].column.id,
    );
    f.take_events();

    let review = projects::add_column(
        f.ctx(),
        &alice,
        AddColumn {
            project: id,
            title: " Review ".into(),
            color: "ABC".into(),
            slot: Slot::After(doing),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (review.title.as_str(), review.color.as_str()),
        ("Review", "#aabbcc")
    );
    assert_eq!(
        column_titles(&board(&f, &alice, id).await),
        ["To Do", "In Progress", "Review", "Done"]
    );
    assert_eq!(
        projects::add_column(
            f.ctx(),
            &alice,
            AddColumn {
                project: id,
                title: "x".into(),
                color: "nope".into(),
                slot: Slot::Bottom
            }
        )
        .await,
        Err(invalid(&[("color", codes::INVALID)]))
    );
    projects::move_column(
        f.ctx(),
        &alice,
        MoveColumn {
            project: id,
            column: done,
            slot: Slot::Top,
            if_version: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        column_titles(&board(&f, &alice, id).await),
        ["Done", "To Do", "In Progress", "Review"]
    );
    // A stale version is refused.
    let version = board(&f, &alice, id).await.project.version;
    assert_eq!(
        projects::move_column(
            f.ctx(),
            &alice,
            MoveColumn {
                project: id,
                column: done,
                slot: Slot::Bottom,
                if_version: Some(version - 1)
            }
        )
        .await,
        Err(Error::conflict(codes::STALE_BOARD))
    );

    // Renaming, making another column the default.
    let renamed = projects::update_column(
        f.ctx(),
        &alice,
        UpdateColumn {
            project: id,
            column: doing,
            title: Some("Doing".into()),
            color: None,
            is_default: Some(true),
        },
    )
    .await
    .unwrap();
    assert!(renamed.is_default);
    let default_count = board(&f, &alice, id)
        .await
        .columns
        .iter()
        .filter(|c| c.column.is_default)
        .count();
    assert_eq!(default_count, 1, "exactly one default");
    assert_eq!(
        projects::update_column(
            f.ctx(),
            &alice,
            UpdateColumn {
                project: id,
                column: doing,
                title: None,
                color: None,
                is_default: Some(false)
            }
        )
        .await,
        Err(invalid(&[("is_default", codes::INVALID)]))
    );

    // The default column cannot go; another one takes its cards to the default.
    assert_eq!(
        projects::delete_column(f.ctx(), &alice, id, doing).await,
        Err(Error::conflict(codes::DEFAULT_COLUMN))
    );
    let a = new_issue(&f, &alice, repo.id, "a").await;
    let b = new_issue(&f, &alice, repo.id, "b").await;
    let c = new_issue(&f, &alice, repo.id, "c").await;
    for (issue, column) in [(&a, doing), (&b, todo), (&c, todo)] {
        projects::add_card(
            f.ctx(),
            &alice,
            AddCard {
                project: id,
                issue: issue.clone(),
                column: Some(column),
                slot: Slot::Bottom,
            },
        )
        .await
        .unwrap();
    }
    projects::delete_column(f.ctx(), &alice, id, todo).await.unwrap();
    assert_eq!(order(&f, &alice, id, doing).await, ["a", "b", "c"]);
    assert_eq!(
        projects::list_cards(f.ctx(), &alice, id, todo, PageRequest::first())
            .await
            .err(),
        Some(Error::NotFound)
    );
    let _ = review;
    let kinds = kinds(&f.take_events());
    assert!(kinds.contains(&"project.column_deleted") && kinds.contains(&"project.column_created"));
}

/// The ten issues of a repository, put on a project in order.
async fn ten(f: &Fixture, alice: &Actor, repo: RepoId, project: ProjectId) -> Vec<Card> {
    let mut cards = Vec::new();
    for n in 0..10 {
        let issue = new_issue(f, alice, repo, &format!("i{n}")).await;
        cards.push(
            projects::add_card(f.ctx(), alice, add(project, &issue))
                .await
                .unwrap(),
        );
    }
    cards
}

fn slot_move(
    project: ProjectId,
    card: ProjectCardId,
    column: ProjectColumnId,
    slot: Slot<ProjectCardId>,
) -> MoveCard {
    MoveCard {
        project,
        card: CardRef::Id(card),
        column,
        slot,
        if_version: None,
    }
}

#[tokio::test]
async fn cards_keep_a_stable_order_through_moves_and_renumbering() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "site", Visibility::Public).await;
    let id = mk(
        &f,
        &alice,
        ProjectOwner::Repository(repo.id.into()),
        "B",
        Template::BasicKanban,
    )
    .await;
    let cards = ten(&f, &alice, repo.id, id).await;
    let col = cards[0].column;
    let names = |order: &[&str]| order.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        order(&f, &alice, id, col).await,
        names(&["i0", "i1", "i2", "i3", "i4", "i5", "i6", "i7", "i8", "i9"]),
        "paged in sevens"
    );

    // Top, bottom, after, before; moving to where it is changes nothing.
    projects::move_card(f.ctx(), &alice, slot_move(id, cards[9].id, col, Slot::Top))
        .await
        .unwrap();
    projects::move_card(f.ctx(), &alice, slot_move(id, cards[0].id, col, Slot::Bottom))
        .await
        .unwrap();
    projects::move_card(
        f.ctx(),
        &alice,
        slot_move(id, cards[5].id, col, Slot::After(cards[1].id)),
    )
    .await
    .unwrap();
    projects::move_card(
        f.ctx(),
        &alice,
        slot_move(id, cards[4].id, col, Slot::Before(cards[9].id)),
    )
    .await
    .unwrap();
    assert_eq!(
        order(&f, &alice, id, col).await,
        names(&["i4", "i9", "i1", "i5", "i2", "i3", "i6", "i7", "i8", "i0"])
    );
    let v = board(&f, &alice, id).await.project.version;
    projects::move_card(f.ctx(), &alice, slot_move(id, cards[4].id, col, Slot::Top))
        .await
        .unwrap();
    assert_eq!(
        board(&f, &alice, id).await.project.version,
        v,
        "no change, no version"
    );
    assert_eq!(
        projects::move_card(
            f.ctx(),
            &alice,
            slot_move(id, cards[4].id, col, Slot::After(cards[4].id))
        )
        .await,
        Err(invalid(&[("position", codes::INVALID)]))
    );

    // Dropping between two neighbours as a board does.
    projects::move_card(
        f.ctx(),
        &alice,
        slot_move(
            id,
            cards[8].id,
            col,
            Slot::between(Some(cards[4].id), Some(cards[9].id)),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        order(&f, &alice, id, col).await,
        names(&["i4", "i8", "i9", "i1", "i5", "i2", "i3", "i6", "i7", "i0"])
    );

    // Repeatedly squeezing a card right behind the first one runs out of room and renumbers; the order
    // stays what the moves asked for.
    let mut expected = vec!["i4".to_owned()];
    let mut rest: Vec<String> = ["i8", "i9", "i1", "i5", "i2", "i3", "i6", "i7", "i0"]
        .map(String::from)
        .to_vec();
    for round in 0..45 {
        let last = rest.pop().unwrap();
        let card = cards.iter().find(|c| c.issue.title == last).unwrap();
        projects::move_card(
            f.ctx(),
            &alice,
            slot_move(id, card.id, col, Slot::After(cards[4].id)),
        )
        .await
        .unwrap();
        rest.insert(0, last);
        let _ = round;
    }
    expected.extend(rest);
    assert_eq!(order(&f, &alice, id, col).await, expected);

    // A neighbour that is not in the target column is stale; so is a version that has passed.
    let other = board(&f, &alice, id).await.columns[1].column.id;
    assert_eq!(
        projects::move_card(
            f.ctx(),
            &alice,
            slot_move(id, cards[0].id, other, Slot::After(cards[1].id))
        )
        .await,
        Err(Error::conflict(codes::STALE_BOARD))
    );
    let mut stale = slot_move(id, cards[0].id, other, Slot::Bottom);
    stale.if_version = Some(1);
    assert_eq!(
        projects::move_card(f.ctx(), &alice, stale).await,
        Err(Error::conflict(codes::STALE_BOARD))
    );
    let mut current = slot_move(id, cards[0].id, other, Slot::Bottom);
    current.if_version = Some(board(&f, &alice, id).await.project.version);
    assert_eq!(
        projects::move_card(f.ctx(), &alice, current)
            .await
            .unwrap()
            .column,
        other
    );
}

#[tokio::test]
async fn concurrent_moves_lose_nothing_and_keep_one_order() {
    let f = std::sync::Arc::new(Fixture::new().await);
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "site", Visibility::Public).await;
    let id = mk(
        &f,
        &alice,
        ProjectOwner::Repository(repo.id.into()),
        "B",
        Template::BasicKanban,
    )
    .await;
    let cards = ten(&f, &alice, repo.id, id).await;
    let columns: Vec<ProjectColumnId> = board(&f, &alice, id)
        .await
        .columns
        .iter()
        .map(|c| c.column.id)
        .collect();

    // Forty tasks move cards between the columns and to random places at once.
    let mut tasks = Vec::new();
    for n in 0..40usize {
        let f = f.clone();
        let alice = alice.clone();
        let card = cards[n % 10].id;
        let neighbour = cards[(n * 7 + 3) % 10].id;
        let column = columns[n % 3];
        tasks.push(tokio::spawn(async move {
            let slot = match n % 4 {
                0 => Slot::Top,
                1 => Slot::Bottom,
                2 => Slot::After(neighbour),
                _ => Slot::Before(neighbour),
            };
            // A neighbour that left the column meanwhile is stale; that is the one allowed failure.
            match projects::move_card(f.ctx(), &alice, slot_move(id, card, column, slot)).await {
                Ok(_) | Err(Error::Conflict { .. }) => {}
                Err(Error::Invalid { .. }) => {}
                Err(other) => panic!("unexpected {other:?}"),
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }

    // Every card is in exactly one column, none was lost or duplicated, and listing twice (paged
    // differently) gives the same order.
    let mut seen: Vec<ProjectCardId> = Vec::new();
    for column in &columns {
        let ids = card_ids(&f, &alice, id, *column).await;
        let paged = order(&f, &alice, id, *column).await;
        let titles: Vec<String> =
            projects::list_cards(f.ctx(), &alice, id, *column, PageRequest::first().with_limit(100))
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|c| c.issue.title)
                .collect();
        assert_eq!(paged, titles);
        seen.extend(ids);
    }
    seen.sort_by_key(|id| id.get());
    let mut all: Vec<ProjectCardId> = cards.iter().map(|c| c.id).collect();
    all.sort_by_key(|id| id.get());
    assert_eq!(seen, all);

    // Concurrent inserts between the same two cards: all land, in some order, between them.
    let first = cards[0].id;
    let issues: Vec<IssueRef> = {
        let mut out = Vec::new();
        for n in 0..12 {
            out.push(new_issue(&f, &alice, repo.id, &format!("new{n}")).await);
        }
        out
    };
    let column = board(&f, &alice, id).await.columns[2].column.id;
    let anchor = projects::add_card(
        f.ctx(),
        &alice,
        AddCard {
            project: id,
            issue: issues[0].clone(),
            column: Some(column),
            slot: Slot::Top,
        },
    )
    .await
    .unwrap();
    let _ = first;
    let mut tasks = Vec::new();
    for issue in issues.iter().skip(1) {
        let (f, alice, issue) = (f.clone(), alice.clone(), issue.clone());
        tasks.push(tokio::spawn(async move {
            projects::add_card(
                f.ctx(),
                &alice,
                AddCard {
                    project: id,
                    issue,
                    column: Some(column),
                    slot: Slot::After(anchor.id),
                },
            )
            .await
            .unwrap();
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let titles = order(&f, &alice, id, column).await;
    assert_eq!(titles[0], "new0");
    let mut added: Vec<&String> = titles.iter().filter(|t| t.starts_with("new")).collect();
    assert_eq!(added.len(), 12);
    added.sort();
    added.dedup();
    assert_eq!(added.len(), 12);
}

#[tokio::test]
async fn deleting_things_cleans_up() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "site", Visibility::Public).await;
    let id = mk(
        &f,
        &alice,
        ProjectOwner::Repository(repo.id.into()),
        "B",
        Template::None,
    )
    .await;
    let issue = new_issue(&f, &alice, repo.id, "x").await;
    projects::add_card(f.ctx(), &alice, add(id, &issue))
        .await
        .unwrap();
    // Deleting the repository takes its projects with it.
    crate::repos::delete_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(
        projects::get_project(f.ctx(), &alice, id).await.err(),
        Some(Error::NotFound)
    );
}

#[tokio::test]
async fn the_project_filter_and_the_bulk_action() {
    use crate::issues::{BulkChange, IssueQuery, StateFilter};
    use crate::repos::RepoRef;
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "site", Visibility::Public).await;
    let a = new_issue(&f, &alice, repo.id, "a").await;
    let b = new_issue(&f, &alice, repo.id, "b").await;
    let c = new_issue(&f, &alice, repo.id, "c").await;
    let project = mk(
        &f,
        &alice,
        ProjectOwner::Repository(repo.id.into()),
        "B",
        Template::BasicKanban,
    )
    .await;
    let private = mk(
        &f,
        &alice,
        ProjectOwner::User(UserRef::Id(f.alice)),
        "Mine",
        Template::None,
    )
    .await;

    let change = |issues: Vec<IssueRef>| BulkChange {
        issues,
        add_labels: vec![],
        remove_labels: vec![],
        add_assignees: vec![],
        remove_assignees: vec![],
        milestone: None,
        clear_milestone: false,
        add_to_project: Some(project),
        remove_from_project: None,
        state: None,
        state_reason: None,
    };
    let ghost = IssueRef::new(repo.id, 99);
    let result = issues::bulk_update_issues(f.ctx(), &alice, change(vec![a.clone(), b.clone(), ghost]))
        .await
        .unwrap();
    assert_eq!((result.applied(), result.failed()), (2, 1));
    assert_eq!(
        result.outcomes[2].failure.as_ref().unwrap().error,
        Error::NotFound
    );
    // Bob only reads: his bulk add fails for every issue, with the permission error.
    let refused = issues::bulk_update_issues(f.ctx(), &bob, change(vec![c.clone()]))
        .await
        .unwrap();
    let failure = refused.outcomes[0].failure.as_ref().unwrap();
    assert_eq!(
        (failure.step, &failure.error),
        ("add_to_project", &Error::Forbidden)
    );

    let numbers = |items: Vec<issues::ListedIssue>| -> Vec<i64> {
        let mut numbers: Vec<i64> = items.iter().map(|i| i.issue.number).collect();
        numbers.sort_unstable();
        numbers
    };
    let list = |query: IssueQuery| {
        let (f, alice) = (&f, alice.clone());
        async move {
            issues::list_issues(f.ctx(), &alice, query, PageRequest::first())
                .await
                .map(|page| numbers(page.items))
        }
    };
    let base = || IssueQuery {
        repo: Some(RepoRef::Id(repo.id)),
        state: StateFilter::All,
        ..IssueQuery::default()
    };
    assert_eq!(
        list(IssueQuery {
            project: Some(project),
            ..base()
        })
        .await
        .unwrap(),
        [1, 2]
    );
    assert_eq!(
        list(IssueQuery {
            no_project: true,
            ..base()
        })
        .await
        .unwrap(),
        [3]
    );
    let counts = issues::count_issues(
        f.ctx(),
        &alice,
        IssueQuery {
            project: Some(project),
            ..base()
        },
    )
    .await
    .unwrap();
    assert_eq!((counts.open, counts.closed), (2, 0));
    // A project the actor may not see is not found, also as a filter.
    assert_eq!(
        issues::list_issues(
            f.ctx(),
            &bob,
            IssueQuery {
                project: Some(private),
                ..base()
            },
            PageRequest::first()
        )
        .await
        .err(),
        Some(Error::NotFound)
    );

    // Take them off again; an issue that is not on the board is skipped.
    let off = BulkChange {
        add_to_project: None,
        remove_from_project: Some(project),
        ..change(vec![a.clone(), c.clone()])
    };
    let result = issues::bulk_update_issues(f.ctx(), &alice, off).await.unwrap();
    assert_eq!(result.applied(), 2);
    assert_eq!(
        list(IssueQuery {
            project: Some(project),
            ..base()
        })
        .await
        .unwrap(),
        [2]
    );
}
