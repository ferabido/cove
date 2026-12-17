//! Issues (E10.1): numbering (also under concurrent creation), the life of an issue, comments, the
//! timeline and its consistency when a comment is deleted, the versions of edited content, the unit
//! switch, the permission rules of `issues/policy.rs`, validation, events and query budgets.

use std::collections::BTreeSet;

use cove_store::count_queries;

use super::repos::{Fixture, invalid, token, user};
use super::repos_access::{collaborate, make_user};
use crate::events::Event;
use crate::issues::{
    self, Comment, CreateComment, CreateIssue, EditComment, Issue, IssueKind, IssueRef, IssueState,
    StateReason, TimelineEntry, TimelineEvent, UpdateIssue,
};
use crate::repos::{self, RepoRef, Role, Visibility};
use crate::{Actor, CommentId, Error, PageRequest, RepoId, codes};

fn open(repo: RepoId, title: &str) -> CreateIssue {
    CreateIssue {
        repo: repo.into(),
        title: title.to_owned(),
        body: format!("about {title}"),
    }
}

async fn new_issue(f: &Fixture, actor: &Actor, repo: RepoId, title: &str) -> Issue {
    issues::create_issue(f.ctx(), actor, open(repo, title))
        .await
        .unwrap()
}

async fn comment(
    f: &Fixture,
    actor: &Actor,
    repo: RepoId,
    number: i64,
    body: &str,
) -> Result<Comment, Error> {
    let input = CreateComment {
        issue: IssueRef::new(repo, number),
        body: body.to_owned(),
    };
    issues::create_comment(f.ctx(), actor, input).await
}

fn edit_body(repo: RepoId, number: i64, body: &str) -> UpdateIssue {
    UpdateIssue {
        issue: IssueRef::new(repo, number),
        title: None,
        body: Some(body.to_owned()),
    }
}

fn edit_title(repo: RepoId, number: i64, title: &str) -> UpdateIssue {
    UpdateIssue {
        issue: IssueRef::new(repo, number),
        title: Some(title.to_owned()),
        body: None,
    }
}

fn edit_comment(repo: RepoId, number: i64, id: CommentId, body: &str) -> EditComment {
    EditComment {
        issue: IssueRef::new(repo, number),
        comment: id,
        body: body.to_owned(),
    }
}

/// The whole timeline, read page by page with `limit`.
async fn timeline(
    f: &Fixture,
    actor: &Actor,
    issue: IssueRef,
    limit: u32,
) -> Result<Vec<TimelineEntry>, Error> {
    let mut all = Vec::new();
    let mut page = PageRequest::first().with_limit(limit);
    loop {
        let got = issues::list_timeline(f.ctx(), actor, issue.clone(), page).await?;
        all.extend(got.items);
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(limit),
            None => return Ok(all),
        }
    }
}

/// A short form of a timeline: `c:<body>`, `closed:<reason>`, `reopened`, `title:<from>><to>`.
fn short(entries: &[TimelineEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| match &entry.event {
            TimelineEvent::Comment { body, .. } => format!("c:{body}"),
            TimelineEvent::Closed { reason } => format!("closed:{reason:?}"),
            TimelineEvent::Reopened => "reopened".to_owned(),
            TimelineEvent::TitleChanged { from, to } => format!("title:{from}>{to}"),
            TimelineEvent::Referenced { source } => {
                format!("ref:{}/{}#{}", source.owner, source.repository, source.number)
            }
            other => format!("{other:?}"),
        })
        .collect()
}

fn ok<T>(result: Result<T, Error>) -> Result<(), Error> {
    result.map(|_| ())
}

#[tokio::test]
async fn issues_are_numbered_per_repository_and_read_back() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let other = f.create(f.alice, "other", Visibility::Public).await;
    f.take_events();

    // Bob may open an issue in Alice's public repository: any signed-in reader takes part.
    let first = issues::create_issue(
        f.ctx(),
        &bob,
        CreateIssue {
            repo: RepoRef::name("ALICE", "Demo"),
            title: "  Crash on start  ".into(),
            body: "It *crashes*.\n<script>kept as text</script>".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(first.number, 1);
    assert_eq!(first.title, "Crash on start");
    assert_eq!(first.body, "It *crashes*.\n<script>kept as text</script>");
    assert_eq!(first.kind, IssueKind::Issue);
    assert_eq!(first.state, IssueState::Open);
    assert_eq!(first.author.as_ref().map(|a| a.name.as_str()), Some("bob"));
    assert_eq!((first.comment_count, first.edited_at), (0, None));
    assert_eq!(first.created_at, first.updated_at);
    let second = new_issue(&f, &alice, repo.id, "Second").await;
    assert_eq!(second.number, 2);
    // Another repository has its own numbers.
    assert_eq!(new_issue(&f, &alice, other.id, "Elsewhere").await.number, 1);
    assert_eq!(new_issue(&f, &alice, repo.id, "Third").await.number, 3);

    let got = issues::get_issue(f.ctx(), &Actor::Anonymous, IssueRef::new(repo.id, 1))
        .await
        .unwrap();
    assert_eq!(got, first);
    for number in [0, -1, 4, 99] {
        assert_eq!(
            ok(issues::get_issue(f.ctx(), &alice, IssueRef::new(repo.id, number)).await),
            Err(Error::NotFound),
            "#{number}"
        );
    }

    let events = f.take_events();
    assert_eq!(events.len(), 4);
    match &events[0].event {
        Event::IssueOpened(event) => {
            assert_eq!(
                (event.repository, event.issue, event.number),
                (repo.id, first.id, 1)
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(events[0].event.kind(), "issue.opened");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creation_never_duplicates_a_number() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "busy", Visibility::Public).await;
    let other = f.create(f.bob, "busy", Visibility::Public).await;
    let mut tasks = Vec::new();
    for i in 0..60 {
        let ctx = f.ctx().clone();
        let (who, target) = if i % 3 == 0 {
            (f.bob, other.id)
        } else {
            (f.alice, repo.id)
        };
        tasks.push(tokio::spawn(async move {
            let actor = user(who, false);
            issues::create_issue(&ctx, &actor, open(target, &format!("issue {i}")))
                .await
                .map(|issue| (issue.repository, issue.number))
        }));
    }
    let mut numbers: Vec<(RepoId, i64)> = Vec::new();
    for task in tasks {
        numbers.push(task.await.unwrap().unwrap());
    }
    let unique: BTreeSet<(RepoId, i64)> = numbers.iter().copied().collect();
    assert_eq!(unique.len(), 60);
    let of = |id: RepoId| -> Vec<i64> { unique.iter().filter(|(r, _)| *r == id).map(|(_, n)| *n).collect() };
    assert_eq!(of(repo.id), (1..=40).collect::<Vec<_>>());
    assert_eq!(of(other.id), (1..=20).collect::<Vec<_>>());
}

#[tokio::test]
async fn edits_closing_and_the_timeline() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let issue = new_issue(&f, &bob, repo.id, "Typo").await;
    let at = IssueRef::new(repo.id, issue.number);
    f.take_events();

    let one = comment(&f, &alice, repo.id, 1, "one").await.unwrap();
    assert_eq!(one.author.as_ref().map(|a| a.id), Some(f.alice));
    f.t.clock.advance(std::time::Duration::from_secs(60));
    let edited = issues::update_issue(f.ctx(), &bob, edit_title(repo.id, 1, "Typo in README"))
        .await
        .unwrap();
    assert_eq!(edited.title, "Typo in README");
    assert!(edited.edited_at.is_some() && edited.updated_at > issue.updated_at);
    let closed = issues::close_issue(f.ctx(), &bob, at.clone(), StateReason::NotPlanned)
        .await
        .unwrap();
    assert_eq!(closed.state, IssueState::Closed);
    assert_eq!(closed.state_reason, Some(StateReason::NotPlanned));
    assert_eq!(closed.closed_by.as_ref().map(|u| u.id), Some(f.bob));
    assert!(closed.closed_at.is_some());
    // Closing again changes nothing, not even the reason.
    let again = issues::close_issue(f.ctx(), &alice, at.clone(), StateReason::Duplicate)
        .await
        .unwrap();
    assert_eq!(again, closed);
    // Comments on closed issues are allowed.
    comment(&f, &bob, repo.id, 1, "two").await.unwrap();
    let reopened = issues::reopen_issue(f.ctx(), &alice, at.clone()).await.unwrap();
    assert_eq!(reopened.state, IssueState::Open);
    assert_eq!(
        (
            reopened.closed_at,
            reopened.closed_by.clone(),
            reopened.state_reason
        ),
        (None, None, None)
    );
    assert_eq!(
        issues::reopen_issue(f.ctx(), &alice, at.clone()).await.unwrap(),
        reopened
    );
    comment(&f, &alice, repo.id, 1, "three").await.unwrap();

    let all = timeline(&f, &bob, at.clone(), 2).await.unwrap();
    assert_eq!(
        short(&all),
        [
            "c:one",
            "title:Typo>Typo in README",
            "closed:NotPlanned",
            "c:two",
            "reopened",
            "c:three"
        ]
    );
    assert_eq!(all[1].actor.as_ref().map(|a| a.id), Some(f.bob));
    let got = issues::get_issue(f.ctx(), &bob, at.clone()).await.unwrap();
    assert_eq!(got.comment_count, 3);

    let kinds: Vec<&str> = f.take_events().iter().map(|e| e.event.kind()).collect();
    assert_eq!(
        kinds,
        [
            "issue.comment_created",
            "issue.edited",
            "issue.closed",
            "issue.comment_created",
            "issue.reopened",
            "issue.comment_created"
        ]
    );

    // A damaged cursor or one of another list is refused.
    let foreign = crate::Cursor::encode("collaborators", &("x", 1));
    assert_eq!(
        ok(issues::list_timeline(f.ctx(), &bob, at, PageRequest::after(foreign)).await),
        Err(invalid(&[("cursor", codes::INVALID)]))
    );
}

#[tokio::test]
async fn deleting_a_comment_keeps_the_timeline_consistent() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    new_issue(&f, &alice, repo.id, "Topic").await;
    let at = IssueRef::new(repo.id, 1);
    let mut ids = Vec::new();
    for body in ["a", "b", "c", "d"] {
        ids.push(comment(&f, &bob, repo.id, 1, body).await.unwrap().id);
    }
    issues::close_issue(f.ctx(), &alice, at.clone(), StateReason::Completed)
        .await
        .unwrap();
    issues::edit_comment(f.ctx(), &bob, edit_comment(repo.id, 1, ids[1], "b2"))
        .await
        .unwrap();

    // A page ending at "b"; then "b" is deleted; the cursor still leads on to "c".
    let first = issues::list_timeline(f.ctx(), &bob, at.clone(), PageRequest::first().with_limit(2))
        .await
        .unwrap();
    assert_eq!(short(&first.items), ["c:a", "c:b2"]);
    f.take_events();
    issues::delete_comment(f.ctx(), &bob, at.clone(), ids[1])
        .await
        .unwrap();
    let rest = issues::list_timeline(
        f.ctx(),
        &bob,
        at.clone(),
        PageRequest::after(first.next_cursor.unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(short(&rest.items), ["c:c", "c:d", "closed:Completed"]);
    assert_eq!(
        short(&timeline(&f, &bob, at.clone(), 1).await.unwrap()),
        ["c:a", "c:c", "c:d", "closed:Completed"]
    );
    let issue = issues::get_issue(f.ctx(), &bob, at.clone()).await.unwrap();
    assert_eq!(issue.comment_count, 3);
    match &f.take_events()[0].event {
        Event::IssueCommentDeleted(event) => assert_eq!(event.comment, ids[1]),
        other => panic!("unexpected {other:?}"),
    }
    // Gone: editing, deleting again, its versions.
    assert_eq!(
        ok(issues::edit_comment(f.ctx(), &bob, edit_comment(repo.id, 1, ids[1], "x")).await),
        Err(Error::NotFound)
    );
    assert_eq!(
        issues::delete_comment(f.ctx(), &bob, at.clone(), ids[1]).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        ok(
            issues::list_content_versions(f.ctx(), &bob, at.clone(), Some(ids[1]), PageRequest::first())
                .await
        ),
        Err(Error::NotFound)
    );
    // A timeline entry that is not a comment is no comment.
    let closed_entry = timeline(&f, &bob, at.clone(), 10).await.unwrap()[3].id;
    assert_eq!(
        issues::delete_comment(f.ctx(), &alice, at.clone(), closed_entry).await,
        Err(Error::NotFound)
    );
    // A comment is addressed through its own issue only.
    new_issue(&f, &alice, repo.id, "Other").await;
    assert_eq!(
        issues::delete_comment(f.ctx(), &alice, IssueRef::new(repo.id, 2), ids[0]).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn edits_keep_the_earlier_versions() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    new_issue(&f, &bob, repo.id, "Topic").await;
    let at = IssueRef::new(repo.id, 1);
    let versions = |comment: Option<CommentId>| {
        let at = at.clone();
        let ctx = f.ctx().clone();
        async move {
            let page =
                issues::list_content_versions(&ctx, &Actor::Anonymous, at, comment, PageRequest::first())
                    .await
                    .unwrap();
            page.items
                .into_iter()
                .map(|v| (v.body, v.editor.map(|e| e.name)))
                .collect::<Vec<_>>()
        }
    };
    // Never edited: no versions.
    assert!(versions(None).await.is_empty());
    // The same text again is no edit.
    let same = issues::update_issue(f.ctx(), &bob, edit_body(repo.id, 1, "about Topic"))
        .await
        .unwrap();
    assert_eq!(same.edited_at, None);
    f.t.clock.advance(std::time::Duration::from_secs(1));
    issues::update_issue(f.ctx(), &bob, edit_body(repo.id, 1, "second"))
        .await
        .unwrap();
    f.t.clock.advance(std::time::Duration::from_secs(1));
    // Alice writes the repository: she edits Bob's body.
    let latest = issues::update_issue(f.ctx(), &alice, edit_body(repo.id, 1, "third"))
        .await
        .unwrap();
    assert_eq!(latest.body, "third");
    let bob_name = Some("bob".to_owned());
    assert_eq!(
        versions(None).await,
        [
            ("third".to_owned(), Some("alice".to_owned())),
            ("second".to_owned(), bob_name.clone()),
            ("about Topic".to_owned(), bob_name.clone()),
        ]
    );
    // A body change is no timeline entry.
    assert!(timeline(&f, &bob, at.clone(), 10).await.unwrap().is_empty());

    // Comments: the same, paginated.
    let c = comment(&f, &bob, repo.id, 1, "v1").await.unwrap();
    for body in ["v2", "v3", "v4"] {
        f.t.clock.advance(std::time::Duration::from_secs(1));
        let edited = issues::edit_comment(f.ctx(), &bob, edit_comment(repo.id, 1, c.id, body))
            .await
            .unwrap();
        assert_eq!(edited.body, body);
        assert!(edited.edited_at.is_some());
    }
    let mut all = Vec::new();
    let mut page = PageRequest::first().with_limit(3);
    loop {
        let got = issues::list_content_versions(f.ctx(), &bob, at.clone(), Some(c.id), page)
            .await
            .unwrap();
        all.extend(got.items.into_iter().map(|v| v.body));
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(3),
            None => break,
        }
    }
    assert_eq!(all, ["v4", "v3", "v2", "v1"]);
    // The body's versions are not mixed with the comment's.
    assert_eq!(versions(None).await.len(), 3);
}

#[tokio::test]
async fn who_may_do_what() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let carol_id = make_user(&f, "carol").await;
    let dave_id = make_user(&f, "dave").await;
    let carol = user(carol_id, false);
    let dave = user(dave_id, false);
    let admin = user(f.admin, true);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    collaborate(&f, repo.id, dave_id, Role::Write).await;
    collaborate(&f, repo.id, carol_id, Role::Read).await;
    let issue = new_issue(&f, &bob, repo.id, "Bob's").await;
    let at = IssueRef::new(repo.id, issue.number);
    let bobs = comment(&f, &bob, repo.id, 1, "by bob").await.unwrap();

    // Carol (a read collaborator; the same for any signed-in user on a public repository) takes part but
    // does not change what is Bob's.
    let carols = comment(&f, &carol, repo.id, 1, "by carol").await.unwrap();
    assert_eq!(
        ok(issues::update_issue(f.ctx(), &carol, edit_title(repo.id, 1, "x")).await),
        Err(Error::Forbidden)
    );
    assert_eq!(
        ok(issues::close_issue(f.ctx(), &carol, at.clone(), StateReason::Completed).await),
        Err(Error::Forbidden)
    );
    assert_eq!(
        ok(issues::edit_comment(f.ctx(), &carol, edit_comment(repo.id, 1, bobs.id, "x")).await),
        Err(Error::Forbidden)
    );
    assert_eq!(
        issues::delete_comment(f.ctx(), &carol, at.clone(), bobs.id).await,
        Err(Error::Forbidden)
    );
    // Her own comment is hers.
    issues::edit_comment(
        f.ctx(),
        &carol,
        edit_comment(repo.id, 1, carols.id, "by carol, edited"),
    )
    .await
    .unwrap();
    // Bob, the author, edits and closes his own issue and comment.
    issues::update_issue(f.ctx(), &bob, edit_title(repo.id, 1, "Bob's issue"))
        .await
        .unwrap();
    issues::close_issue(f.ctx(), &bob, at.clone(), StateReason::Completed)
        .await
        .unwrap();
    issues::reopen_issue(f.ctx(), &bob, at.clone()).await.unwrap();
    // Dave writes the repository: he changes what is not his; so do the owner and administrators.
    issues::edit_comment(f.ctx(), &dave, edit_comment(repo.id, 1, carols.id, "moderated"))
        .await
        .unwrap();
    issues::close_issue(f.ctx(), &dave, at.clone(), StateReason::Duplicate)
        .await
        .unwrap();
    issues::reopen_issue(f.ctx(), &alice, at.clone()).await.unwrap();
    issues::update_issue(f.ctx(), &admin, edit_body(repo.id, 1, "by root"))
        .await
        .unwrap();
    issues::delete_comment(f.ctx(), &dave, at.clone(), carols.id)
        .await
        .unwrap();

    // Anonymous visitors read, and are asked to sign in for anything else.
    issues::get_issue(f.ctx(), &Actor::Anonymous, at.clone())
        .await
        .unwrap();
    assert_eq!(
        ok(issues::create_issue(f.ctx(), &Actor::Anonymous, open(repo.id, "anon")).await),
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        ok(comment(&f, &Actor::Anonymous, repo.id, 1, "anon").await),
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        ok(issues::close_issue(f.ctx(), &Actor::Anonymous, at.clone(), StateReason::Completed).await),
        Err(Error::Unauthenticated)
    );

    // Tokens: `read:issue` reads, also for the author; `write:issue` writes; read-only never writes;
    // `write:repository` alone does not reach issues.
    let bob_read = token(f.bob, false, "read:issue", None, false);
    issues::get_issue(f.ctx(), &bob_read, at.clone()).await.unwrap();
    assert_eq!(
        ok(issues::update_issue(f.ctx(), &bob_read, edit_title(repo.id, 1, "x")).await),
        Err(Error::Forbidden)
    );
    assert_eq!(
        ok(issues::create_issue(f.ctx(), &bob_read, open(repo.id, "x")).await),
        Err(Error::Forbidden)
    );
    let bob_write = token(f.bob, false, "write:issue", None, false);
    issues::create_issue(f.ctx(), &bob_write, open(repo.id, "by token"))
        .await
        .unwrap();
    let dave_read_only = token(dave_id, false, "all", None, true);
    assert_eq!(
        ok(issues::close_issue(f.ctx(), &dave_read_only, at.clone(), StateReason::Completed).await),
        Err(Error::Forbidden)
    );
    let dave_issue_read = token(dave_id, false, "read:issue,write:repository", None, false);
    assert_eq!(
        ok(issues::close_issue(f.ctx(), &dave_issue_read, at.clone(), StateReason::Completed).await),
        Err(Error::Forbidden)
    );
    let alice_repo_only = token(f.alice, false, "write:repository", None, false);
    assert_eq!(
        ok(issues::get_issue(f.ctx(), &alice_repo_only, at.clone()).await),
        Err(Error::Forbidden)
    );
    let elsewhere = token(f.alice, false, "all", Some(&[RepoId::new(9999)]), false);
    assert_eq!(
        ok(issues::get_issue(f.ctx(), &elsewhere, at.clone()).await),
        Err(Error::NotFound)
    );

    // `System` moderates, but authors nothing.
    assert_eq!(
        ok(issues::create_issue(f.ctx(), &Actor::System, open(repo.id, "sys")).await),
        Err(Error::Forbidden)
    );
    let closed = issues::close_issue(f.ctx(), &Actor::System, at.clone(), StateReason::Completed)
        .await
        .unwrap();
    assert_eq!((closed.state, closed.closed_by), (IssueState::Closed, None));
    let entries = timeline(&f, &bob, at.clone(), 50).await.unwrap();
    assert_eq!(entries.last().unwrap().actor, None);

    // A private repository: those who may not see it get "not found", whatever they ask.
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    new_issue(&f, &alice, secret.id, "hidden").await;
    let hidden = IssueRef::new(secret.id, 1);
    assert_eq!(
        ok(issues::get_issue(f.ctx(), &bob, hidden.clone()).await),
        Err(Error::NotFound)
    );
    assert_eq!(
        ok(issues::get_issue(f.ctx(), &bob, IssueRef::new(secret.id, 2)).await),
        Err(Error::NotFound)
    );
    assert_eq!(
        ok(issues::create_issue(f.ctx(), &bob, open(secret.id, "x")).await),
        Err(Error::NotFound)
    );
    assert_eq!(
        ok(issues::list_timeline(f.ctx(), &bob, hidden.clone(), PageRequest::first()).await),
        Err(Error::NotFound)
    );
    collaborate(&f, secret.id, f.bob, Role::Read).await;
    comment(&f, &bob, secret.id, 1, "now I see it").await.unwrap();
}

#[tokio::test]
async fn an_archived_repository_refuses_changes_after_the_permission() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let carol = user(make_user(&f, "carol").await, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    new_issue(&f, &bob, repo.id, "Before").await;
    let at = IssueRef::new(repo.id, 1);
    let c = comment(&f, &bob, repo.id, 1, "before").await.unwrap();
    repos::archive_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    let archived = Err(Error::conflict(codes::REPOSITORY_ARCHIVED));
    assert_eq!(
        ok(issues::create_issue(f.ctx(), &bob, open(repo.id, "x")).await),
        archived
    );
    assert_eq!(ok(comment(&f, &bob, repo.id, 1, "x").await), archived);
    assert_eq!(
        ok(issues::close_issue(f.ctx(), &alice, at.clone(), StateReason::Completed).await),
        archived
    );
    assert_eq!(
        ok(issues::edit_comment(f.ctx(), &bob, edit_comment(repo.id, 1, c.id, "x")).await),
        archived
    );
    assert_eq!(
        issues::delete_comment(f.ctx(), &bob, at.clone(), c.id).await,
        archived
    );
    // Who may not change it anyway is told so first.
    assert_eq!(
        ok(issues::close_issue(f.ctx(), &carol, at.clone(), StateReason::Completed).await),
        Err(Error::Forbidden)
    );
    // Reading goes on.
    assert_eq!(timeline(&f, &carol, at, 10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_issues_unit_can_be_switched_off() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let admin = user(f.admin, true);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    new_issue(&f, &bob, repo.id, "Kept").await;
    let at = IssueRef::new(repo.id, 1);
    assert_eq!(
        issues::issues_enabled(f.ctx(), &bob, repo.id.into()).await,
        Ok(true)
    );
    // Only admins of the repository switch it.
    assert_eq!(
        issues::set_issues_enabled(f.ctx(), &bob, repo.id.into(), false).await,
        Err(Error::Forbidden)
    );
    f.take_events();
    assert_eq!(
        issues::set_issues_enabled(f.ctx(), &alice, repo.id.into(), false).await,
        Ok(false)
    );
    match &f.take_events()[..] {
        [envelope] => match &envelope.event {
            Event::RepositoryUpdated(event) => assert_eq!(event.changed, ["issues_enabled"]),
            other => panic!("unexpected {other:?}"),
        },
        other => panic!("unexpected {other:?}"),
    }
    // Again: nothing changes, nothing is published.
    issues::set_issues_enabled(f.ctx(), &alice, repo.id.into(), false)
        .await
        .unwrap();
    assert!(f.take_events().is_empty());
    assert_eq!(
        issues::issues_enabled(f.ctx(), &bob, repo.id.into()).await,
        Ok(false)
    );

    // Off: like the unit did not exist, for everyone.
    for actor in [&alice, &bob, &admin, &Actor::System, &Actor::Anonymous] {
        assert_eq!(
            ok(issues::get_issue(f.ctx(), actor, at.clone()).await),
            Err(Error::NotFound)
        );
        assert_eq!(
            ok(issues::list_timeline(f.ctx(), actor, at.clone(), PageRequest::first()).await),
            Err(Error::NotFound)
        );
        assert_eq!(
            ok(issues::create_issue(f.ctx(), actor, open(repo.id, "x")).await),
            Err(Error::NotFound)
        );
        assert_eq!(
            ok(issues::close_issue(f.ctx(), actor, at.clone(), StateReason::Completed).await),
            Err(Error::NotFound)
        );
    }
    // The repository itself is still there.
    repos::get_repository(f.ctx(), &bob, repo.id.into())
        .await
        .unwrap();

    // On again: the issues are back, numbering goes on.
    issues::set_issues_enabled(f.ctx(), &alice, repo.id.into(), true)
        .await
        .unwrap();
    assert_eq!(issues::get_issue(f.ctx(), &bob, at).await.unwrap().title, "Kept");
    assert_eq!(new_issue(&f, &bob, repo.id, "Next").await.number, 2);
}

#[tokio::test]
async fn validation() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let long_title = "x".repeat(issues::TITLE_MAX_LEN + 1);
    let long_body = "y".repeat(issues::BODY_MAX_LEN + 1);
    let cases = [
        ("   ", "", vec![("title", codes::REQUIRED)]),
        (long_title.as_str(), "", vec![("title", codes::TOO_LONG)]),
        ("two\nlines", "", vec![("title", codes::INVALID)]),
        ("ok", long_body.as_str(), vec![("body", codes::TOO_LONG)]),
        (
            "",
            "nul\0",
            vec![("title", codes::REQUIRED), ("body", codes::INVALID)],
        ),
    ];
    for (title, body, fields) in cases {
        let input = CreateIssue {
            repo: repo.id.into(),
            title: title.to_owned(),
            body: body.to_owned(),
        };
        assert_eq!(
            ok(issues::create_issue(f.ctx(), &alice, input).await),
            Err(invalid(&fields)),
            "{title:?}"
        );
    }
    // A title of exactly the limit (in characters, not bytes) is fine.
    new_issue(&f, &alice, repo.id, &"ä".repeat(issues::TITLE_MAX_LEN)).await;
    // Nothing was numbered by the refused attempts.
    assert_eq!(new_issue(&f, &alice, repo.id, "two").await.number, 2);
    assert_eq!(
        ok(comment(&f, &alice, repo.id, 1, " \n ").await),
        Err(invalid(&[("body", codes::REQUIRED)]))
    );
    let c = comment(&f, &alice, repo.id, 1, "fine").await.unwrap();
    assert_eq!(
        ok(issues::edit_comment(f.ctx(), &alice, edit_comment(repo.id, 1, c.id, "")).await),
        Err(invalid(&[("body", codes::REQUIRED)]))
    );
    assert_eq!(
        ok(issues::update_issue(f.ctx(), &alice, edit_title(repo.id, 1, "")).await),
        Err(invalid(&[("title", codes::REQUIRED)]))
    );
}

#[tokio::test]
async fn query_budgets() {
    let f = Fixture::new().await;
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let at = IssueRef::new(repo.id, 1);
    let (created, queries) = count_queries(issues::create_issue(f.ctx(), &bob, open(repo.id, "t"))).await;
    created.unwrap();
    // 5 plus the activity stream entry of the transaction (E17.5).
    assert!(queries <= 6, "create: {queries} queries");
    for i in 0..30 {
        comment(&f, &bob, repo.id, 1, &format!("c{i}")).await.unwrap();
    }
    let (got, queries) = count_queries(issues::get_issue(f.ctx(), &bob, at.clone())).await;
    got.unwrap();
    assert!(queries <= 3, "get: {queries} queries");
    let (page, queries) = count_queries(issues::list_timeline(
        f.ctx(),
        &bob,
        at.clone(),
        PageRequest::first().with_limit(100),
    ))
    .await;
    assert_eq!(page.unwrap().items.len(), 30);
    assert!(queries <= 4, "timeline: {queries} queries");
    let (commented, queries) = count_queries(comment(&f, &bob, repo.id, 1, "more")).await;
    commented.unwrap();
    assert!(queries <= 7, "comment: {queries} queries"); // plus the activity entry (E17.5)
}

#[test]
fn every_issue_service_calls_the_access_check_and_changes_through_the_policy() {
    let source = include_str!("../issues/mod.rs");
    assert_eq!(super::repos_access::bypassing(source), Vec::<String>::new());
    let functions = super::repos_access::top_level_functions(source);
    let names: Vec<&str> = functions.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "create_issue",
            "get_issue",
            "update_issue",
            "close_issue",
            "reopen_issue",
            "create_comment",
            "edit_comment",
            "delete_comment",
            "list_timeline",
            "list_content_versions",
            "list_participants",
            "issues_enabled",
            "set_issues_enabled",
            "comment_issue_ref",
        ]
    );
    // Every change but the unit switch (a setting, decided by `access` alone) asks the policy.
    for (name, body) in &functions {
        let reads = matches!(
            name.as_str(),
            "get_issue"
                | "list_timeline"
                | "list_content_versions"
                | "list_participants"
                | "issues_enabled"
                | "comment_issue_ref"
        );
        let setting = name == "set_issues_enabled";
        assert_eq!(body.contains("policy::"), !reads && !setting, "{name}");
        if setting {
            assert!(body.contains("Wanted::SETTINGS"), "{name}");
        }
    }
}

#[tokio::test]
async fn participants_are_the_author_and_the_commenters_in_order() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let carol_id = make_user(&f, "carol").await;
    let carol = user(carol_id, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let at = IssueRef::new(repo.id, 1);
    new_issue(&f, &bob, repo.id, "Bob's").await;
    let names = |users: Vec<issues::IssueUser>| users.into_iter().map(|u| u.name).collect::<Vec<_>>();
    assert_eq!(
        names(
            issues::list_participants(f.ctx(), &Actor::Anonymous, at.clone())
                .await
                .unwrap()
        ),
        ["bob"]
    );
    comment(&f, &carol, repo.id, 1, "first").await.unwrap();
    comment(&f, &bob, repo.id, 1, "again").await.unwrap();
    // Closing is not taking part.
    issues::close_issue(f.ctx(), &alice, at.clone(), StateReason::Completed)
        .await
        .unwrap();
    assert_eq!(
        names(
            issues::list_participants(f.ctx(), &alice, at.clone())
                .await
                .unwrap()
        ),
        ["bob", "carol"]
    );
    comment(&f, &alice, repo.id, 1, "last").await.unwrap();
    let (found, queries) = count_queries(issues::list_participants(f.ctx(), &alice, at.clone())).await;
    assert_eq!(names(found.unwrap()), ["bob", "carol", "alice"]);
    assert!(queries <= 3, "participants: {queries} queries");
    // Whoever may not read the issue may not ask.
    let private = f.create(f.alice, "priv", Visibility::Private).await;
    new_issue(&f, &alice, private.id, "secret").await;
    assert_eq!(
        issues::list_participants(f.ctx(), &bob, IssueRef::new(private.id, 1)).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        issues::list_participants(f.ctx(), &bob, IssueRef::new(repo.id, 9)).await,
        Err(Error::NotFound)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_timeline_keeps_its_order_while_writers_run() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "busy", Visibility::Public).await;
    let mut users = Vec::new();
    for n in 0..4 {
        users.push(make_user(&f, &format!("writer{n}")).await);
    }
    for id in &users {
        collaborate(&f, repo.id, *id, Role::Write).await;
    }
    let author = user(f.alice, false);
    new_issue(&f, &author, repo.id, "contended").await;
    let at = IssueRef::new(repo.id, 1);

    let mut tasks = Vec::new();
    for (n, who) in users.iter().copied().enumerate() {
        let ctx = f.ctx().clone();
        let at = at.clone();
        let repo_id = repo.id;
        tasks.push(tokio::spawn(async move {
            let actor = user(who, false);
            for i in 0..15 {
                let comment = CreateComment {
                    issue: at.clone(),
                    body: format!("w{n} c{i}"),
                };
                issues::create_comment(&ctx, &actor, comment).await.unwrap();
                match (n + i) % 5 {
                    0 => {
                        issues::close_issue(&ctx, &actor, at.clone(), StateReason::Completed)
                            .await
                            .unwrap();
                    }
                    1 => {
                        issues::reopen_issue(&ctx, &actor, at.clone()).await.unwrap();
                    }
                    2 => {
                        let edit = edit_title(repo_id, at.number, &format!("title {n}-{i}"));
                        issues::update_issue(&ctx, &actor, edit).await.unwrap();
                    }
                    _ => {}
                }
            }
        }));
    }
    // A reader pages through the timeline while the writers run: each pass must be in order, without
    // repeats, and a prefix of what comes later.
    let reader = {
        let ctx = f.ctx().clone();
        let at = at.clone();
        tokio::spawn(async move {
            let actor = Actor::Anonymous;
            let mut snapshots = Vec::new();
            for _ in 0..40 {
                let mut ids = Vec::new();
                let mut page = PageRequest::first().with_limit(7);
                loop {
                    let got = issues::list_timeline(&ctx, &actor, at.clone(), page)
                        .await
                        .unwrap();
                    ids.extend(got.items.iter().map(|e| e.id));
                    match got.next_cursor {
                        Some(cursor) => page = PageRequest::after(cursor).with_limit(7),
                        None => break,
                    }
                }
                snapshots.push(ids);
                tokio::task::yield_now().await;
            }
            snapshots
        })
    };
    for task in tasks {
        task.await.unwrap();
    }
    let snapshots = reader.await.unwrap();

    let last = timeline(&f, &author, at.clone(), 7).await.unwrap();
    let final_ids: Vec<_> = last.iter().map(|e| e.id).collect();
    let unique: BTreeSet<_> = final_ids.iter().map(|id| id.get()).collect();
    assert_eq!(unique.len(), final_ids.len(), "no entry twice");
    let times: Vec<_> = last.iter().map(|e| (e.created_at, e.id.get())).collect();
    assert!(
        times.windows(2).all(|w| w[0] < w[1]),
        "strictly ordered by (time, id)"
    );
    let comments = last
        .iter()
        .filter(|e| matches!(e.event, TimelineEvent::Comment { .. }))
        .count();
    assert_eq!(comments, 60);
    let issue = issues::get_issue(f.ctx(), &author, at.clone()).await.unwrap();
    assert_eq!(issue.comment_count, 60);
    for snapshot in &snapshots {
        assert!(
            final_ids.starts_with(snapshot),
            "a page-by-page read is a prefix of the final timeline"
        );
    }
}
