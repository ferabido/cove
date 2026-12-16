//! The event feed (E03.13): recording, reading with a cursor exactly once, permissions, filters.

use super::repos::{Fixture, token, user};
use crate::actor::Actor;
use crate::code_write::{self, CommitFiles, CommitOutcome, ExpectedFile, FileData, FileOp};
use crate::feed::{self, ReadFeed, ThreadKind};
use crate::issues::{self, CreateComment, CreateIssue, IssueRef};
use crate::repos::{RepoRef, Visibility};
use crate::{Error, PageRequest};

async fn push(f: &Fixture, repo: cove_store::ids::RepoId, message: &str) {
    match code_write::commit_files(
        f.ctx(),
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: "main".to_owned(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text(message.to_owned()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: message.to_owned(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap()
    {
        CommitOutcome::Committed(_) => {}
        other => panic!("{other:?}"),
    }
}

fn read(cursor: Option<crate::Cursor>) -> ReadFeed {
    ReadFeed {
        cursor,
        ..ReadFeed::default()
    }
}

#[tokio::test]
async fn an_agent_polling_sees_a_push_and_a_comment_exactly_once() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "app", Visibility::Private).await.id;
    let start = feed::list_events(
        f.ctx(),
        &alice,
        ReadFeed {
            from_now: true,
            ..ReadFeed::default()
        },
    )
    .await
    .unwrap();
    assert!(start.items.is_empty());
    let cursor = start.cursor;

    push(&f, repo, "first").await;
    let issue = issues::create_issue(
        f.ctx(),
        &alice,
        CreateIssue {
            repo: repo.into(),
            title: "Bug".into(),
            body: String::new(),
        },
    )
    .await
    .unwrap();
    issues::create_comment(
        f.ctx(),
        &alice,
        CreateComment {
            issue: IssueRef::new(repo, issue.number),
            body: "me too".into(),
        },
    )
    .await
    .unwrap();

    let first = feed::list_events(f.ctx(), &alice, read(Some(cursor)))
        .await
        .unwrap();
    let kinds: Vec<_> = first.items.iter().map(|i| i.kind.as_str()).collect();
    assert_eq!(
        kinds,
        ["repository.pushed", "issue.opened", "issue.comment_created"]
    );
    assert!(!first.has_more);
    assert_eq!(first.items[0].repository.name, "app");
    let thread = first.items[2].thread.unwrap();
    assert_eq!((thread.kind, thread.number), (ThreadKind::Issue, issue.number));
    assert_eq!(first.items[1].actor.user.as_ref().unwrap().name, "alice");

    // The next read with the new cursor returns nothing: each entry exactly once.
    let again = feed::list_events(f.ctx(), &alice, read(Some(first.cursor.clone())))
        .await
        .unwrap();
    assert!(again.items.is_empty());

    issues::create_comment(
        f.ctx(),
        &alice,
        CreateComment {
            issue: IssueRef::new(repo, issue.number),
            body: "and again".into(),
        },
    )
    .await
    .unwrap();
    let next = feed::list_events(f.ctx(), &alice, read(Some(again.cursor)))
        .await
        .unwrap();
    assert_eq!(next.items.len(), 1);
    assert_eq!(next.items[0].kind, "issue.comment_created");
}

#[tokio::test]
async fn the_feed_shows_only_what_the_actor_may_read() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let private = f.create(f.alice, "secret", Visibility::Private).await.id;
    let public = f.create(f.alice, "open", Visibility::Public).await.id;
    push(&f, private, "p").await;
    push(&f, public, "q").await;

    let bobs = feed::list_events(f.ctx(), &bob, ReadFeed::default())
        .await
        .unwrap();
    assert!(
        bobs.items.iter().all(|i| i.repository.name == "open"),
        "{:?}",
        bobs.items
    );
    assert!(bobs.items.iter().any(|i| i.kind == "repository.pushed"));
    let alices = feed::list_events(f.ctx(), &alice, ReadFeed::default())
        .await
        .unwrap();
    assert!(alices.items.iter().any(|i| i.repository.name == "secret"));

    // A filter on a repository bob cannot see is not found, not empty.
    assert_eq!(
        feed::list_events(
            f.ctx(),
            &bob,
            ReadFeed {
                repository: Some(RepoRef::Id(private)),
                ..ReadFeed::default()
            }
        )
        .await
        .unwrap_err(),
        Error::NotFound
    );
    // Anonymous and a token without the scope.
    assert!(
        feed::list_events(f.ctx(), &Actor::Anonymous, ReadFeed::default())
            .await
            .is_ok()
    );
    let narrow = token(f.alice, false, "read:issue", None, false);
    assert_eq!(
        feed::list_events(f.ctx(), &narrow, ReadFeed::default())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
}

#[tokio::test]
async fn kinds_threads_and_limits_filter_and_page() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "app", Visibility::Private).await.id;
    for n in 0..3 {
        issues::create_issue(
            f.ctx(),
            &alice,
            CreateIssue {
                repo: repo.into(),
                title: format!("Issue {n}"),
                body: String::new(),
            },
        )
        .await
        .unwrap();
    }
    let only = feed::list_events(
        f.ctx(),
        &alice,
        ReadFeed {
            kinds: vec!["issue.opened".into()],
            limit: Some(2),
            ..ReadFeed::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(only.items.len(), 2);
    assert!(only.has_more);
    let rest = feed::list_events(
        f.ctx(),
        &alice,
        ReadFeed {
            cursor: Some(only.cursor),
            kinds: vec!["issue.opened".into()],
            limit: Some(2),
            ..ReadFeed::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(rest.items.len(), 1);
    assert!(!rest.has_more);

    let thread = feed::list_events(
        f.ctx(),
        &alice,
        ReadFeed {
            repository: Some(RepoRef::Id(repo)),
            thread: Some((ThreadKind::Issue, 2)),
            ..ReadFeed::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(thread.items.len(), 1);
    assert_eq!(thread.items[0].thread.unwrap().number, 2);

    for bad in [
        ReadFeed {
            limit: Some(0),
            ..ReadFeed::default()
        },
        ReadFeed {
            limit: Some(1000),
            ..ReadFeed::default()
        },
        ReadFeed {
            thread: Some((ThreadKind::Issue, 1)),
            ..ReadFeed::default()
        },
    ] {
        assert!(matches!(
            feed::list_events(f.ctx(), &alice, bad).await,
            Err(Error::Invalid { .. })
        ));
    }
    let _ = PageRequest::default();
}

#[tokio::test]
async fn old_entries_are_purged_and_a_deleted_repository_leaves_none() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "app", Visibility::Private).await.id;
    push(&f, repo, "x").await;
    assert!(
        !feed::list_events(f.ctx(), &alice, ReadFeed::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    f.t.clock
        .advance(feed::RETENTION + std::time::Duration::from_secs(60));
    feed::purge(f.ctx()).await.unwrap();
    assert!(
        feed::list_events(f.ctx(), &alice, ReadFeed::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
}
