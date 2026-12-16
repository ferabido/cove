//! The activity stream (E17.5) and the heatmap (E17.6): recording, permission filtering, private
//! activity, the repository summary and the query budget.

use cove_store::count_queries;

use super::repos::{Fixture, user};
use crate::activity::{self, ActivityFilter, ActivityKind, Period};
use crate::issues::{self, CreateComment, CreateIssue, IssueRef};
use crate::orgs::OrgRef;
use crate::repos::{RepoRef, Visibility};
use crate::users::UserRef;
use crate::{Actor, PageRequest};

async fn open_issue(f: &Fixture, actor: &Actor, repo: cove_store::ids::RepoId, title: &str) -> i64 {
    issues::create_issue(
        f.ctx(),
        actor,
        CreateIssue {
            repo: repo.into(),
            title: title.into(),
            body: String::new(),
        },
    )
    .await
    .unwrap()
    .number
}

fn kinds(items: &[activity::Activity]) -> Vec<&'static str> {
    items.iter().map(|a| a.kind.as_str()).collect()
}

async fn user_feed(f: &Fixture, viewer: &Actor, name: &str) -> Vec<activity::Activity> {
    activity::list_user_activity(
        f.ctx(),
        viewer,
        UserRef::Name(name.into()),
        ActivityFilter::default(),
        PageRequest::first(),
    )
    .await
    .unwrap()
    .items
}

#[tokio::test]
async fn actions_are_recorded_newest_first_with_their_thread() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "app", Visibility::Public).await.id;
    let number = open_issue(&f, &alice, repo, "Bug").await;
    issues::create_comment(
        f.ctx(),
        &alice,
        CreateComment {
            issue: IssueRef::new(repo, number),
            body: "me too".into(),
        },
    )
    .await
    .unwrap();
    let items = user_feed(&f, &Actor::Anonymous, "alice").await;
    assert_eq!(
        kinds(&items),
        ["issue_commented", "issue_opened", "repository_created"]
    );
    let thread = items[0].thread.as_ref().unwrap();
    assert_eq!((thread.number, thread.title.as_str()), (number, "Bug"));
    assert_eq!(items[0].repository.name, "app");
    assert_eq!(items[0].actor.name, "alice");
    // Kinds filter.
    let only = activity::list_user_activity(
        f.ctx(),
        &Actor::Anonymous,
        UserRef::Name("alice".into()),
        ActivityFilter {
            kinds: vec![ActivityKind::IssueOpened],
            ..ActivityFilter::default()
        },
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(kinds(&only.items), ["issue_opened"]);
}

#[tokio::test]
async fn a_private_repository_has_no_activity_for_those_who_cannot_read_it() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "secret", Visibility::Private).await.id;
    open_issue(&f, &alice, repo, "Hidden").await;
    assert_eq!(user_feed(&f, &alice, "alice").await.len(), 2);
    assert!(user_feed(&f, &bob, "alice").await.is_empty());
    assert!(user_feed(&f, &Actor::Anonymous, "alice").await.is_empty());
    let hidden = activity::list_repository_activity(
        f.ctx(),
        &bob,
        RepoRef::Id(repo),
        ActivityFilter::default(),
        PageRequest::first(),
    )
    .await;
    assert!(matches!(hidden, Err(crate::Error::NotFound)));
    // The summary and the heatmap respect it too.
    assert!(
        activity::repository_activity_summary(f.ctx(), &bob, RepoRef::Id(repo), Period::Week)
            .await
            .is_err()
    );
    let map = activity::contribution_heatmap(f.ctx(), &bob, UserRef::Name("alice".into()))
        .await
        .unwrap();
    assert!(map.is_empty());
    let map = activity::contribution_heatmap(f.ctx(), &alice, UserRef::Name("alice".into()))
        .await
        .unwrap();
    assert_eq!(map.iter().map(|d| d.contributions).sum::<u64>(), 2);
    // Making it public shows the past actions.
    let preview =
        crate::repos::preview_visibility_change(f.ctx(), &alice, RepoRef::Id(repo), Visibility::Public)
            .await
            .unwrap();
    crate::repos::change_visibility(
        f.ctx(),
        &alice,
        crate::repos::ChangeVisibility {
            repo: RepoRef::Id(repo),
            visibility: Visibility::Public,
            confirm: preview.confirm,
        },
    )
    .await
    .unwrap();
    assert_eq!(user_feed(&f, &bob, "alice").await.len(), 2);
}

#[tokio::test]
async fn private_activity_is_visible_to_the_user_and_administrators_only() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let admin = user(f.admin, true);
    f.create(f.alice, "open", Visibility::Public).await;
    assert_eq!(user_feed(&f, &bob, "alice").await.len(), 1);
    assert!(
        activity::set_activity_private(f.ctx(), &alice, UserRef::Name("alice".into()), true)
            .await
            .unwrap()
    );
    assert!(user_feed(&f, &bob, "alice").await.is_empty());
    assert!(user_feed(&f, &Actor::Anonymous, "alice").await.is_empty());
    assert_eq!(user_feed(&f, &alice, "alice").await.len(), 1);
    assert_eq!(user_feed(&f, &admin, "alice").await.len(), 1);
    // Bob cannot change or read Alice's setting.
    assert!(
        activity::set_activity_private(f.ctx(), &bob, UserRef::Name("alice".into()), false)
            .await
            .is_err()
    );
    // The repository feed hides her actions as well.
    let repo = activity::list_repository_activity(
        f.ctx(),
        &bob,
        RepoRef::Name {
            owner: "alice".into(),
            name: "open".into(),
        },
        ActivityFilter::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert!(repo.items.is_empty());
    activity::set_activity_private(f.ctx(), &alice, UserRef::Name("alice".into()), false)
        .await
        .unwrap();
    assert_eq!(user_feed(&f, &bob, "alice").await.len(), 1);
}

#[tokio::test]
async fn the_dashboard_and_the_summary_count_what_happened() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "app", Visibility::Public).await.id;
    let number = open_issue(&f, &bob, repo, "From bob").await;
    issues::close_issue(
        f.ctx(),
        &alice,
        IssueRef::new(repo, number),
        issues::StateReason::Completed,
    )
    .await
    .unwrap();
    let dash =
        activity::list_dashboard_activity(f.ctx(), &alice, ActivityFilter::default(), PageRequest::first())
            .await
            .unwrap();
    // Alice owns the repository: she sees her own and Bob's actions in it.
    assert_eq!(
        kinds(&dash.items),
        ["issue_closed", "issue_opened", "repository_created"]
    );
    let bob_dash =
        activity::list_dashboard_activity(f.ctx(), &bob, ActivityFilter::default(), PageRequest::first())
            .await
            .unwrap();
    assert_eq!(kinds(&bob_dash.items), ["issue_opened"]);
    assert!(matches!(
        activity::list_dashboard_activity(
            f.ctx(),
            &Actor::Anonymous,
            ActivityFilter::default(),
            PageRequest::first()
        )
        .await,
        Err(crate::Error::Unauthenticated)
    ));
    let summary =
        activity::repository_activity_summary(f.ctx(), &Actor::Anonymous, RepoRef::Id(repo), Period::Day)
            .await
            .unwrap();
    assert_eq!(
        (summary.issues_opened, summary.issues_closed, summary.total),
        (1, 1, 3)
    );
    assert_eq!(summary.active_users.len(), 2);
    assert_eq!(summary.active_users[0].user.name, "alice");
}

#[tokio::test]
async fn organization_feeds_cover_the_repositories_of_the_organization() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let org = crate::orgs::create_organization(
        f.ctx(),
        &alice,
        crate::orgs::CreateOrganization {
            name: "acme".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    crate::repos::create_repository(
        f.ctx(),
        &alice,
        crate::repos::CreateRepository {
            name: "tools".into(),
            owner: Some(UserRef::Id(org.id)),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let list = |viewer: Actor| {
        let ctx = f.ctx();
        async move {
            activity::list_organization_activity(
                ctx,
                &viewer,
                OrgRef::Name("acme".into()),
                ActivityFilter::default(),
                PageRequest::first(),
            )
            .await
            .map(|p| p.items.len())
        }
    };
    assert_eq!(list(alice.clone()).await.unwrap(), 1);
    let bob = user(f.bob, false);
    assert_eq!(list(bob).await.unwrap(), 0);
}

#[tokio::test]
async fn a_page_of_the_feed_costs_a_fixed_number_of_queries() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "app", Visibility::Public).await.id;
    for n in 0..3 {
        open_issue(&f, &alice, repo, &format!("t{n}")).await;
    }
    let (_, small) = count_queries(async {
        user_feed(&f, &alice, "alice").await;
    })
    .await;
    for n in 3..12 {
        open_issue(&f, &alice, repo, &format!("t{n}")).await;
    }
    let (_, large) = count_queries(async {
        user_feed(&f, &alice, "alice").await;
    })
    .await;
    assert_eq!(small, large, "more activity must not cost more queries");
    assert!(small <= 4, "{small} queries");
}

#[tokio::test]
async fn pages_continue_after_their_cursor() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "app", Visibility::Public).await.id;
    for n in 0..4 {
        open_issue(&f, &alice, repo, &format!("t{n}")).await;
    }
    let first = activity::list_user_activity(
        f.ctx(),
        &alice,
        UserRef::Name("alice".into()),
        ActivityFilter::default(),
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(first.items.len(), 2);
    let second = activity::list_user_activity(
        f.ctx(),
        &alice,
        UserRef::Name("alice".into()),
        ActivityFilter::default(),
        PageRequest::after(first.next_cursor.unwrap()).with_limit(10),
    )
    .await
    .unwrap();
    assert_eq!(second.items.len(), 3);
    assert!(second.next_cursor.is_none());
    assert!(second.items[0].id < first.items[1].id);
}

async fn write_readme(f: &Fixture, repo: cove_store::ids::RepoId, text: &str) {
    use crate::code_write::{self, CommitFiles, CommitOutcome, ExpectedFile, FileData, FileOp};
    let done = code_write::commit_files(
        f.ctx(),
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: "main".to_owned(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "README.md".into(),
                content: FileData::Text(text.to_owned()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "readme".to_owned(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    assert!(matches!(done, CommitOutcome::Committed(_)));
}

#[tokio::test]
async fn the_profile_readme_comes_from_the_dot_profile_repository() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let ctx = f.ctx();
    let readme = |viewer: Actor| async move {
        activity::get_profile_readme(ctx, &viewer, UserRef::Name("alice".into()))
            .await
            .unwrap()
    };
    assert!(readme(bob.clone()).await.is_none());
    let repo = f.create(f.alice, ".profile", Visibility::Private).await.id;
    assert!(readme(alice.clone()).await.is_none(), "empty repository");
    write_readme(&f, repo, "# Hello\n").await;
    let own = readme(alice.clone()).await.unwrap();
    assert_eq!(
        (own.repository.as_str(), own.text.as_str()),
        ("alice/.profile", "# Hello\n")
    );
    assert!(
        readme(bob.clone()).await.is_none(),
        "a private .profile stays private"
    );
    let preview =
        crate::repos::preview_visibility_change(f.ctx(), &alice, RepoRef::Id(repo), Visibility::Public)
            .await
            .unwrap();
    crate::repos::change_visibility(
        f.ctx(),
        &alice,
        crate::repos::ChangeVisibility {
            repo: RepoRef::Id(repo),
            visibility: Visibility::Public,
            confirm: preview.confirm,
        },
    )
    .await
    .unwrap();
    assert!(readme(bob).await.is_some());
}
