//! Global search (E16.1): the qualifiers and the permission filtering of every kind of result.

use super::repos::{Fixture, user};
use super::repos_access::{collaborate, make_user};
use crate::issues::{self, CreateIssue, CreateLabel, IssueRef, LabelRef, StateReason};
use crate::repos::{Role, Visibility};
use crate::search::{self, Results, SearchKind};
use crate::{Actor, Error, PageRequest, codes};

async fn open(f: &Fixture, actor: &Actor, repo: &str, title: &str, body: &str) -> i64 {
    let repo = crate::repos::RepoRef::name("alice", repo);
    issues::create_issue(
        f.ctx(),
        actor,
        CreateIssue {
            repo,
            title: title.to_owned(),
            body: body.to_owned(),
        },
    )
    .await
    .unwrap()
    .number
}

async fn find(f: &Fixture, actor: &Actor, query: &str, kind: SearchKind) -> Results {
    search::search(f.ctx(), actor, query, kind, PageRequest::first())
        .await
        .unwrap()
}

/// `repo#number` of the issue hits.
fn issue_hits(results: Results) -> Vec<String> {
    let Results::Issues(page) = results else {
        panic!("not issues");
    };
    let mut hits: Vec<String> = page
        .items
        .iter()
        .map(|i| format!("{}/{}#{}", i.repository.owner, i.repository.name, i.issue.number))
        .collect();
    hits.sort();
    hits
}

fn repo_hits(results: Results) -> Vec<String> {
    let Results::Repositories(page) = results else {
        panic!("not repositories");
    };
    page.items.into_iter().map(|r| r.full_name).collect()
}

async fn fixture() -> (Fixture, Actor, Actor) {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    f.create(f.alice, "demo", Visibility::Public).await;
    f.create(f.alice, "secret", Visibility::Private).await;
    open(&f, &alice, "demo", "Crash on start", "stack trace").await; // 1
    open(&f, &bob, "demo", "Slow start", "takes ages").await; // 2
    open(&f, &alice, "demo", "Docs typo", "crash in the docs").await; // 3
    open(&f, &alice, "secret", "Crash in secret", "private").await; // 1
    (f, alice, bob)
}

#[tokio::test]
async fn text_and_qualifiers_narrow_the_issues() {
    let (f, alice, _bob) = fixture().await;
    let create_label = CreateLabel {
        repo: crate::repos::RepoRef::name("alice", "demo"),
        name: "bug".into(),
        color: "#ff0000".into(),
        description: String::new(),
        exclusive: false,
    };
    issues::create_label(f.ctx(), &alice, create_label).await.unwrap();
    let demo = || crate::repos::RepoRef::name("alice", "demo");
    let first = IssueRef::new(demo(), 1);
    issues::add_issue_label(f.ctx(), &alice, first.clone(), LabelRef::Name("bug".into()))
        .await
        .unwrap();
    issues::close_issue(f.ctx(), &alice, IssueRef::new(demo(), 3), StateReason::Completed)
        .await
        .unwrap();

    let q = |text: &'static str| find(&f, &alice, text, SearchKind::Issues);
    // Words must all occur; all states by default.
    assert_eq!(
        issue_hits(q("crash").await),
        ["alice/demo#1", "alice/demo#3", "alice/secret#1"]
    );
    // Qualifiers.
    assert_eq!(
        issue_hits(q("crash repo:alice/demo").await),
        ["alice/demo#1", "alice/demo#3"]
    );
    assert_eq!(
        issue_hits(q("crash is:open repo:alice/demo").await),
        ["alice/demo#1"]
    );
    assert_eq!(issue_hits(q("crash is:closed").await), ["alice/demo#3"]);
    assert_eq!(issue_hits(q("start author:bob").await), ["alice/demo#2"]);
    assert_eq!(issue_hits(q("label:bug").await), ["alice/demo#1"]);
    assert_eq!(issue_hits(q("label:BUG crash").await), ["alice/demo#1"]);
    assert!(issue_hits(q("label:missing").await).is_empty());
    // Only qualifiers, no words, is a valid query.
    assert_eq!(issue_hits(q("is:closed").await), ["alice/demo#3"]);
    // The kind: nothing is a pull request, `is:pr` empties the issues, `is:issue` leaves them.
    assert!(issue_hits(q("crash is:pr").await).is_empty());
    assert_eq!(issue_hits(q("crash is:issue repo:alice/demo").await).len(), 2);
    let pulls = find(&f, &alice, "crash", SearchKind::PullRequests).await;
    assert!(issue_hits(pulls).is_empty());
    // Qualifiers of another kind empty the kind.
    assert!(issue_hits(q("crash owner:alice").await).is_empty());
    assert!(issue_hits(q("crash language:rust").await).is_empty());
}

#[tokio::test]
async fn private_repositories_and_their_issues_stay_hidden() {
    let (f, alice, bob) = fixture().await;
    let anonymous = Actor::Anonymous;
    // The owner sees everything.
    assert_eq!(
        issue_hits(find(&f, &alice, "crash", SearchKind::Issues).await),
        ["alice/demo#1", "alice/demo#3", "alice/secret#1"]
    );
    assert_eq!(
        repo_hits(find(&f, &alice, "secret", SearchKind::Repositories).await),
        ["alice/secret"]
    );
    // Bob and anonymous do not, whatever the qualifier says.
    for who in [&bob, &anonymous] {
        assert_eq!(
            issue_hits(find(&f, who, "crash", SearchKind::Issues).await),
            ["alice/demo#1", "alice/demo#3"]
        );
        assert!(issue_hits(find(&f, who, "crash repo:alice/secret", SearchKind::Issues).await).is_empty());
        assert!(repo_hits(find(&f, who, "secret", SearchKind::Repositories).await).is_empty());
        assert!(repo_hits(find(&f, who, "repo:alice/secret", SearchKind::Repositories).await).is_empty());
        assert!(repo_hits(find(&f, who, "owner:alice", SearchKind::Repositories).await) == ["alice/demo"]);
    }
    // A collaborator with read access sees them.
    collaborate(
        &f,
        crate::repos::get_repository(f.ctx(), &alice, crate::repos::RepoRef::name("alice", "secret"))
            .await
            .unwrap()
            .id,
        f.bob,
        Role::Read,
    )
    .await;
    assert_eq!(
        issue_hits(find(&f, &bob, "crash", SearchKind::Issues).await),
        ["alice/demo#1", "alice/demo#3", "alice/secret#1"]
    );
    assert_eq!(
        repo_hits(find(&f, &bob, "repo:alice/secret", SearchKind::Repositories).await),
        ["alice/secret"]
    );
}

#[tokio::test]
async fn repositories_users_and_organizations_by_text() {
    let (f, alice, _bob) = fixture().await;
    make_user(&f, "carol").await;
    assert_eq!(
        repo_hits(find(&f, &alice, "dem", SearchKind::Repositories).await),
        ["alice/demo"]
    );
    let Results::Users(users) = find(&f, &alice, "caro", SearchKind::Users).await else {
        panic!()
    };
    assert_eq!(users.items.len(), 1);
    assert_eq!(users.items[0].name, "carol");
    // A qualifier users cannot have empties them.
    let Results::Users(users) = find(&f, &alice, "caro is:open", SearchKind::Users).await else {
        panic!()
    };
    assert!(users.items.is_empty());
    let Results::Organizations(orgs) = find(&f, &alice, "nothing", SearchKind::Organizations).await else {
        panic!()
    };
    assert!(orgs.items.is_empty());
}

#[tokio::test]
async fn the_overview_has_a_section_per_kind() {
    let (f, alice, bob) = fixture().await;
    let all = search::overview(f.ctx(), &alice, "crash", 2).await.unwrap();
    assert_eq!(all.issues.items.len(), 2);
    assert!(all.issues.has_more);
    assert!(all.repositories.items.is_empty());
    let all = search::overview(f.ctx(), &bob, "demo", 5).await.unwrap();
    assert_eq!(all.repositories.items.len(), 1);
    assert!(!all.repositories.has_more);
}

#[tokio::test]
async fn bad_queries_are_refused() {
    let (f, alice, _bob) = fixture().await;
    let blank = search::search(f.ctx(), &alice, "   ", SearchKind::Issues, PageRequest::first()).await;
    assert!(matches!(blank, Err(Error::Invalid { ref fields }) if fields[0].code == codes::REQUIRED));
    let long = "x".repeat(300);
    let too_long = search::search(f.ctx(), &alice, &long, SearchKind::Issues, PageRequest::first()).await;
    assert!(matches!(too_long, Err(Error::Invalid { ref fields }) if fields[0].code == codes::TOO_LONG));
}

#[tokio::test]
async fn an_instance_that_hides_discovery_hides_the_search() {
    let (f, _alice, _bob) = fixture().await;
    crate::instance::update_instance_settings(
        f.ctx(),
        &Actor::System,
        crate::instance::UpdateInstanceSettings {
            discovery_requires_sign_in: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let denied = search::search(
        f.ctx(),
        &Actor::Anonymous,
        "crash",
        SearchKind::Issues,
        PageRequest::first(),
    )
    .await;
    assert_eq!(denied, Err(Error::Unauthenticated));
}

#[tokio::test]
async fn pages_follow_the_cursor() {
    let (f, alice, _bob) = fixture().await;
    let first = search::search(
        f.ctx(),
        &alice,
        "crash",
        SearchKind::Issues,
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    let Results::Issues(first) = first else { panic!() };
    assert_eq!(first.items.len(), 2);
    let cursor = first.next_cursor.expect("a second page");
    let second = search::search(
        f.ctx(),
        &alice,
        "crash",
        SearchKind::Issues,
        PageRequest::after(cursor).with_limit(2),
    )
    .await
    .unwrap();
    let Results::Issues(second) = second else { panic!() };
    assert_eq!(second.items.len(), 1);
    assert!(second.next_cursor.is_none());
}
