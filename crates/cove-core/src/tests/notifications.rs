//! Watching, subscriptions and the notification inbox (E13.1, E13.2): who is notified by which event
//! (the table is in `notifications/rules.rs`), the access rule at notification time, the inbox services
//! and the query budget with 10,000 notifications.

use std::time::{Duration, Instant};

use cove_store::count_queries;
use cove_store::ids::{IssueId, RepoId, UserId};
use cove_store::notifications as store;
use cove_store::watching;
use cove_store::{Timestamp, WriteTx};

use super::repos::{Fixture, token, user};
use super::repos_access::{collaborate, make_user};
use crate::issues::{self, AssigneeChange, CreateComment, CreateIssue, IssueRef, StateReason};
use crate::notifications::{
    self, MarkRead, Notification, NotificationFilter, NotificationState, Reason, SubscriptionState,
    WatchLevel,
};
use crate::repos::{RepoRef, Role, Visibility};
use crate::users::UserRef;
use crate::{Actor, Error, NotificationId, PageRequest, codes};

async fn open(f: &Fixture, actor: &Actor, repo: RepoId, title: &str, body: &str) -> i64 {
    let input = CreateIssue {
        repo: repo.into(),
        title: title.to_owned(),
        body: body.to_owned(),
    };
    let number = issues::create_issue(f.ctx(), actor, input).await.unwrap().number;
    f.settle().await;
    number
}

async fn comment(f: &Fixture, actor: &Actor, repo: RepoId, number: i64, body: &str) {
    let input = CreateComment {
        issue: IssueRef::new(repo, number),
        body: body.to_owned(),
    };
    issues::create_comment(f.ctx(), actor, input).await.unwrap();
    f.settle().await;
}

/// The whole inbox of a user (every state), newest first.
async fn inbox(f: &Fixture, who: UserId) -> Vec<Notification> {
    let actor = user(who, false);
    let filter = NotificationFilter {
        state: NotificationState::All,
        ..Default::default()
    };
    let mut all = Vec::new();
    let mut page = PageRequest::first().with_limit(100);
    loop {
        let got = notifications::list_notifications(f.ctx(), &actor, filter.clone(), page)
            .await
            .unwrap();
        all.extend(got.items);
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(100),
            None => return all,
        }
    }
}

/// `kind/reason` of every entry of a user's inbox, newest first.
async fn summary(f: &Fixture, who: UserId) -> Vec<String> {
    inbox(f, who)
        .await
        .iter()
        .map(|n| format!("#{} {}/{}", n.number, n.kind, n.reason.as_str()))
        .collect()
}

async fn unread(f: &Fixture, who: UserId) -> i64 {
    notifications::get_notification_counts(f.ctx(), &user(who, false), false)
        .await
        .unwrap()
        .unread
}

async fn subscription(
    f: &Fixture,
    who: UserId,
    repo: RepoId,
    number: i64,
) -> notifications::IssueSubscription {
    notifications::get_issue_subscription(f.ctx(), &user(who, false), IssueRef::new(repo, number))
        .await
        .unwrap()
}

/// alice owns the public repository `demo`; bob and carol are readers.
async fn world() -> (Fixture, crate::repos::Repository, UserId) {
    let f = Fixture::with_notifications().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let carol = make_user(&f, "carol").await;
    f.settle().await;
    (f, repo, carol)
}

// ---------------------------------------------------------------------------------------------------
// Who is notified

#[tokio::test]
async fn the_owner_of_a_new_repository_watches_it_and_hears_of_new_issues() {
    let (f, repo, carol) = world().await;
    let status = notifications::get_repository_watch(f.ctx(), &user(f.alice, false), repo.id.into())
        .await
        .unwrap();
    assert_eq!(status.level, WatchLevel::All);
    assert_eq!(status.watchers, 1);

    let bob = user(f.bob, false);
    let number = open(&f, &bob, repo.id, "Crash", "it crashes").await;
    assert_eq!(summary(&f, f.alice).await, ["#1 issue.opened/watching"]);
    // The actor hears nothing of their own action; a participating bystander neither.
    assert!(summary(&f, f.bob).await.is_empty());
    assert!(summary(&f, carol).await.is_empty());
    // The author follows their issue.
    let sub = subscription(&f, f.bob, repo.id, number).await;
    assert_eq!(sub.state, SubscriptionState::Following);
    assert_eq!(sub.source.as_deref(), Some("author"));
}

#[tokio::test]
async fn comments_notify_the_followers_once_per_thread_and_update_the_entry() {
    let (f, repo, carol) = world().await;
    let (alice, bob, carol_actor) = (user(f.alice, false), user(f.bob, false), user(carol, false));
    let n = open(&f, &bob, repo.id, "Crash", "").await;

    // Alice (watching) comments: bob follows as the author and is notified; alice is the actor.
    comment(&f, &alice, repo.id, n, "looking").await;
    assert_eq!(summary(&f, f.bob).await, ["#1 issue.comment_created/subscribed"]);
    assert_eq!(summary(&f, f.alice).await, ["#1 issue.opened/watching"]);
    assert_eq!(
        subscription(&f, f.alice, repo.id, n).await.source.as_deref(),
        Some("commenter")
    );

    // Bob reads it; carol comments: one entry for bob again, unread again, now about carol.
    assert!(
        notifications::mark_issue_read(f.ctx(), &bob, IssueRef::new(repo.id, n))
            .await
            .unwrap()
    );
    assert_eq!(unread(&f, f.bob).await, 0);
    comment(&f, &carol_actor, repo.id, n, "same here").await;
    let entries = inbox(&f, f.bob).await;
    assert_eq!(entries.len(), 1);
    assert!(entries[0].unread);
    assert_eq!(entries[0].actor.as_ref().map(|a| a.name.as_str()), Some("carol"));
    assert!(entries[0].comment.is_some());
    // Alice is notified about carol's comment (follower as commenter, and watcher): a single entry.
    assert_eq!(inbox(&f, f.alice).await.len(), 1);
    assert_eq!(inbox(&f, f.alice).await[0].reason, Reason::Subscribed);
    // Carol commented, so she follows now and hears of the next comment.
    comment(&f, &alice, repo.id, n, "fixed").await;
    assert_eq!(summary(&f, carol).await, ["#1 issue.comment_created/subscribed"]);
}

#[tokio::test]
async fn mentions_and_assignments_notify_the_user_who_is_named_and_follow_the_thread() {
    let (f, repo, carol) = world().await;
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    let n = open(&f, &bob, repo.id, "Crash", "").await;

    comment(&f, &bob, repo.id, n, "ping @carol").await;
    let entries = inbox(&f, carol).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(
        (entries[0].kind.as_str(), entries[0].reason),
        ("user.mentioned", Reason::Mentioned)
    );
    assert_eq!(
        subscription(&f, carol, repo.id, n).await.source.as_deref(),
        Some("mentioned")
    );
    // Alice (watching) hears of the comment, not of the mention of somebody else.
    assert_eq!(summary(&f, f.alice).await, ["#1 issue.comment_created/watching"]);

    // The assignee of the issue hears of it and follows it.
    let other = open(&f, &bob, repo.id, "Second", "").await;
    collaborate(&f, repo.id, carol, Role::Write).await;
    issues::add_assignee(
        f.ctx(),
        &alice,
        AssigneeChange {
            issue: IssueRef::new(repo.id, other),
            user: UserRef::Id(carol),
        },
    )
    .await
    .unwrap();
    f.settle().await;
    assert_eq!(
        summary(&f, carol).await,
        ["#2 issue.assigned/assigned", "#1 user.mentioned/mentioned"]
    );
    assert_eq!(
        subscription(&f, carol, repo.id, other).await.source.as_deref(),
        Some("assigned")
    );
}

#[tokio::test]
async fn closing_reaches_the_followers_and_a_mute_silences_a_thread_until_a_mention() {
    let (f, repo, _carol) = world().await;
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    let n = open(&f, &bob, repo.id, "Crash", "").await;

    // Bob mutes his own issue: comments and closes pass him by.
    let muted = notifications::set_issue_subscription(f.ctx(), &bob, IssueRef::new(repo.id, n), false)
        .await
        .unwrap();
    assert_eq!((muted.state, muted.notified), (SubscriptionState::Muted, false));
    comment(&f, &alice, repo.id, n, "hm").await;
    issues::close_issue(f.ctx(), &alice, IssueRef::new(repo.id, n), StateReason::Completed)
        .await
        .unwrap();
    f.settle().await;
    assert!(inbox(&f, f.bob).await.is_empty());

    // A mention overrides the mute and follows again.
    comment(&f, &alice, repo.id, n, "@bob what do you think?").await;
    assert_eq!(summary(&f, f.bob).await, ["#1 user.mentioned/mentioned"]);
    assert_eq!(
        subscription(&f, f.bob, repo.id, n).await.state,
        SubscriptionState::Following
    );

    // Following again: the reopen reaches him.
    issues::reopen_issue(f.ctx(), &alice, IssueRef::new(repo.id, n))
        .await
        .unwrap();
    f.settle().await;
    assert_eq!(summary(&f, f.bob).await, ["#1 issue.reopened/subscribed"]);
}

#[tokio::test]
async fn ignoring_a_repository_silences_everything_and_the_levels_round_trip() {
    let (f, repo, carol) = world().await;
    let (alice, bob, carol_actor) = (user(f.alice, false), user(f.bob, false), user(carol, false));

    for (actor, level) in [
        (&carol_actor, WatchLevel::Ignoring),
        (&alice, WatchLevel::Ignoring),
    ] {
        let status = notifications::set_repository_watch(f.ctx(), actor, repo.id.into(), level)
            .await
            .unwrap();
        assert_eq!(status.level, level);
    }
    let n = open(&f, &bob, repo.id, "Crash", "hey @carol").await;
    comment(&f, &bob, repo.id, n, "@carol @alice").await;
    assert!(inbox(&f, carol).await.is_empty());
    assert!(inbox(&f, f.alice).await.is_empty());

    // Back to the default: the row goes, mentions work again.
    notifications::set_repository_watch(f.ctx(), &carol_actor, repo.id.into(), WatchLevel::Participating)
        .await
        .unwrap();
    comment(&f, &bob, repo.id, n, "@carol again").await;
    assert_eq!(unread(&f, carol).await, 1);

    // The list of watched repositories shows chosen levels only.
    let list = notifications::list_watched_repositories(f.ctx(), &alice, None, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(list.items.len(), 1);
    assert_eq!(
        (list.items[0].name.as_str(), list.items[0].level),
        ("demo", WatchLevel::Ignoring)
    );
    assert!(
        notifications::list_watched_repositories(f.ctx(), &carol_actor, None, PageRequest::first())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        notifications::list_watched_repositories(
            f.ctx(),
            &alice,
            Some(WatchLevel::Participating),
            PageRequest::first()
        )
        .await
        .unwrap_err(),
        Error::invalid("level", codes::INVALID)
    );
}

#[tokio::test]
async fn nobody_is_notified_who_cannot_read_the_issue() {
    let f = Fixture::with_notifications().await;
    let carol = make_user(&f, "carol").await;
    let repo = f.create(f.alice, "secret", Visibility::Private).await;
    let dave = make_user(&f, "dave").await;
    collaborate(&f, repo.id, f.bob, Role::Write).await;
    f.settle().await;
    let bob = user(f.bob, false);

    // Carol and dave have no access but rows that would notify them: a watch and a subscription.
    let n = open(&f, &bob, repo.id, "Plan", "").await;
    {
        let mut tx: WriteTx = f.t.store.write().await.unwrap();
        watching::set_watch(
            &mut tx,
            repo.id,
            carol,
            Some("all"),
            Timestamp::from_unix_millis(1),
        )
        .await
        .unwrap();
        let thread = store::thread(&mut tx, IssueId::new(1)).await.unwrap().unwrap();
        watching::set_subscription(
            &mut tx,
            thread.id,
            dave,
            true,
            "manual",
            Timestamp::from_unix_millis(1),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    comment(&f, &bob, repo.id, n, "hey @carol @dave").await;
    comment(&f, &bob, repo.id, n, "another one").await;
    assert!(inbox(&f, carol).await.is_empty());
    assert!(inbox(&f, dave).await.is_empty());
    // Alice, the owner, hears of it.
    assert_eq!(inbox(&f, f.alice).await.len(), 1);

    // Setting a watch on what one cannot see is "not found".
    assert_eq!(
        notifications::set_repository_watch(f.ctx(), &user(dave, false), repo.id.into(), WatchLevel::All)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        notifications::set_issue_subscription(f.ctx(), &user(dave, false), IssueRef::new(repo.id, n), true)
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn a_new_collaborator_watches_and_an_old_event_replayed_notifies_nobody_twice() {
    let (f, repo, _carol) = world().await;
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    crate::collaborators::add_collaborator(
        f.ctx(),
        &alice,
        crate::collaborators::AddCollaborator {
            repo: repo.id.into(),
            user: UserRef::Id(f.bob),
            role: Role::Write,
        },
    )
    .await
    .unwrap();
    f.settle().await;
    assert_eq!(
        notifications::get_repository_watch(f.ctx(), &bob, repo.id.into())
            .await
            .unwrap()
            .level,
        WatchLevel::All
    );

    f.take_events();
    let n = open(&f, &alice, repo.id, "One", "").await;
    assert_eq!(summary(&f, f.bob).await, ["#1 issue.opened/watching"]);
    // The same envelope again: nothing changes, nobody is told twice.
    let envelope = f
        .take_events()
        .into_iter()
        .find(|e| e.event.kind() == "issue.opened")
        .unwrap();
    assert!(
        notifications::process(f.ctx(), &envelope)
            .await
            .unwrap()
            .is_none()
    );
    comment(&f, &alice, repo.id, n, "x").await;
    let before = inbox(&f, f.bob).await;
    let comment_event = f
        .take_events()
        .into_iter()
        .find(|e| e.event.kind() == "issue.comment_created")
        .unwrap();
    assert!(
        notifications::process(f.ctx(), &comment_event)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(inbox(&f, f.bob).await, before);
}

// ---------------------------------------------------------------------------------------------------
// The inbox

#[tokio::test]
async fn read_pinned_filters_counters_and_cursors() {
    let (f, repo, carol) = world().await;
    let other = f.create(f.alice, "other", Visibility::Public).await;
    f.settle().await;
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    let _ = carol;
    for title in ["a", "b", "c"] {
        f.t.clock.advance(Duration::from_secs(1));
        open(&f, &bob, repo.id, title, "").await;
    }
    f.t.clock.advance(Duration::from_secs(1));
    open(&f, &bob, other.id, "d", "").await;
    f.t.clock.advance(Duration::from_secs(1));
    comment(&f, &bob, repo.id, 1, "bump").await;

    // Newest event first: #1 (the comment), then the other repository's #1, then #3 and #2.
    let all = inbox(&f, f.alice).await;
    let order: Vec<(String, i64)> = all
        .iter()
        .map(|n| (n.repository_name.clone(), n.number))
        .collect();
    assert_eq!(
        order,
        [
            ("demo".into(), 1),
            ("other".into(), 1),
            ("demo".into(), 3),
            ("demo".into(), 2)
        ]
    );
    assert_eq!(all[0].kind, "issue.comment_created");
    let counts = notifications::get_notification_counts(f.ctx(), &alice, true)
        .await
        .unwrap();
    assert_eq!((counts.unread, counts.pinned), (4, 0));
    assert_eq!(
        counts
            .repositories
            .iter()
            .map(|r| (r.name.as_str(), r.unread))
            .collect::<Vec<_>>(),
        [("demo", 3), ("other", 1)]
    );

    // Pages by cursor, two at a time.
    let first = notifications::list_notifications(
        f.ctx(),
        &alice,
        NotificationFilter::default(),
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(first.items.len(), 2);
    let second = notifications::list_notifications(
        f.ctx(),
        &alice,
        NotificationFilter::default(),
        PageRequest::after(first.next_cursor.unwrap()).with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(second.items.iter().map(|n| n.number).collect::<Vec<_>>(), [3, 2]);
    assert!(second.next_cursor.is_none());

    // Mark one by id, one repository, and pin.
    let id: NotificationId = all[3].id;
    assert_eq!(
        notifications::mark_notifications_read(f.ctx(), &alice, MarkRead::Ids(vec![id]))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        notifications::mark_notifications_read(f.ctx(), &alice, MarkRead::Ids(vec![id]))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        notifications::mark_notifications_read(
            f.ctx(),
            &alice,
            MarkRead::Repository(RepoRef::name("alice", "other"))
        )
        .await
        .unwrap(),
        1
    );
    notifications::set_notification_pinned(f.ctx(), &alice, all[1].id, true)
        .await
        .unwrap();
    let filter = |state| NotificationFilter {
        state,
        ..Default::default()
    };
    let list = |state| {
        let alice = alice.clone();
        let f = &f;
        async move {
            notifications::list_notifications(f.ctx(), &alice, filter(state), PageRequest::first())
                .await
                .unwrap()
                .items
                .iter()
                .map(|n| (n.repository_name.clone(), n.number))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        list(NotificationState::Unread).await,
        [("demo".to_owned(), 1), ("demo".to_owned(), 3)]
    );
    assert_eq!(
        list(NotificationState::Read).await,
        [("other".to_owned(), 1), ("demo".to_owned(), 2)]
    );
    assert_eq!(list(NotificationState::Pinned).await, [("other".to_owned(), 1)]);
    let by_repo = NotificationFilter {
        state: NotificationState::All,
        repository: Some(RepoRef::name("alice", "other")),
        ..Default::default()
    };
    assert_eq!(
        notifications::list_notifications(f.ctx(), &alice, by_repo, PageRequest::first())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    let by_kind = NotificationFilter {
        state: NotificationState::All,
        kind: Some("issue.comment_created".into()),
        ..Default::default()
    };
    assert_eq!(
        notifications::list_notifications(f.ctx(), &alice, by_kind, PageRequest::first())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    let bad_kind = NotificationFilter {
        kind: Some("nope".into()),
        ..Default::default()
    };
    assert_eq!(
        notifications::list_notifications(f.ctx(), &alice, bad_kind, PageRequest::first())
            .await
            .unwrap_err(),
        Error::invalid("kind", codes::INVALID)
    );
    let counts = notifications::get_notification_counts(f.ctx(), &alice, false)
        .await
        .unwrap();
    assert_eq!((counts.unread, counts.pinned), (2, 1));

    // Everything up to a time; nobody else's entries are touched.
    assert_eq!(unread(&f, f.bob).await, 0);
    let now = f.ctx().now();
    assert_eq!(
        notifications::mark_notifications_read(f.ctx(), &alice, MarkRead::Before(now))
            .await
            .unwrap(),
        2
    );
    assert_eq!(unread(&f, f.alice).await, 0);
    // Not mine, or not there.
    assert_eq!(
        notifications::set_notification_pinned(f.ctx(), &bob, all[0].id, true)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        notifications::mark_notifications_read(f.ctx(), &alice, MarkRead::Ids(vec![]))
            .await
            .unwrap_err(),
        Error::invalid("ids", codes::OUT_OF_RANGE)
    );
}

#[tokio::test]
async fn entries_of_repositories_that_became_unreadable_are_hidden() {
    let (f, repo, _carol) = world().await;
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    collaborate(&f, repo.id, f.bob, Role::Read).await;
    let n = open(&f, &alice, repo.id, "Plan", "").await;
    comment(&f, &alice, repo.id, n, "@bob look").await;
    assert_eq!(unread(&f, f.bob).await, 1);
    // The repository goes private and bob is no collaborator any more.
    {
        let mut tx = f.t.store.write().await.unwrap();
        cove_store::collaborators::delete(&mut tx, repo.id, f.bob)
            .await
            .unwrap();
        cove_store::repos::set_visibility(&mut tx, repo.id, "private", Timestamp::from_unix_millis(5))
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    assert!(inbox(&f, f.bob).await.is_empty());
    // The counter is the user's own number; reading everything clears it.
    assert_eq!(unread(&f, f.bob).await, 1);
    notifications::mark_notifications_read(f.ctx(), &bob, MarkRead::Before(f.ctx().now()))
        .await
        .unwrap();
    assert_eq!(unread(&f, f.bob).await, 0);
}

#[tokio::test]
async fn scopes_and_anonymous_visitors() {
    let (f, repo, _carol) = world().await;
    let read_only = token(f.alice, false, "read:notification", None, true);
    let writer = token(f.alice, false, "write:notification", None, false);
    let unrelated = token(f.alice, false, "read:repository", None, true);
    assert!(
        notifications::get_notification_counts(f.ctx(), &read_only, false)
            .await
            .is_ok()
    );
    assert_eq!(
        notifications::mark_notifications_read(f.ctx(), &read_only, MarkRead::Before(f.ctx().now()))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert!(
        notifications::mark_notifications_read(f.ctx(), &writer, MarkRead::Before(f.ctx().now()))
            .await
            .is_ok()
    );
    assert_eq!(
        notifications::list_notifications(
            f.ctx(),
            &unrelated,
            NotificationFilter::default(),
            PageRequest::first()
        )
        .await
        .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        notifications::get_notification_counts(f.ctx(), &Actor::Anonymous, false)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        notifications::set_repository_watch(f.ctx(), &Actor::Anonymous, repo.id.into(), WatchLevel::All)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        notifications::get_notification_counts(f.ctx(), &Actor::System, false)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
}

// ---------------------------------------------------------------------------------------------------
// Budgets

/// 10,000 notifications of one user on 10,000 issues of three repositories, inserted through the store.
async fn insert_many(f: &Fixture, repos: &[RepoId], who: UserId, count: i64) {
    let mut tx: WriteTx = f.t.store.write().await.unwrap();
    for n in 0..count {
        let repo = repos[(n % repos.len() as i64) as usize];
        let number = cove_store::issues::next_number(&mut tx, repo).await.unwrap();
        let at = Timestamp::from_unix_millis(1_700_000_000_000 + n * 3);
        let id = cove_store::issues::insert(
            &mut tx,
            &cove_store::issues::NewIssue {
                repository_id: repo,
                number,
                kind: "issue",
                title: &format!("Issue {n}"),
                body: "",
                author_id: Some(f.bob),
                now: at,
            },
        )
        .await
        .unwrap();
        store::upsert(
            &mut tx,
            &store::Notify {
                user: who,
                repository: repo,
                issue: id,
                kind: if n % 4 == 0 {
                    "issue.comment_created"
                } else {
                    "issue.opened"
                },
                reason: "watching",
                actor: Some(f.bob),
                comment: None,
                at,
            },
        )
        .await
        .unwrap();
        if n % 5 == 0 {
            store::mark_read(&mut tx, who, &store::ReadSelection::Issue(id))
                .await
                .unwrap();
        }
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn the_inbox_stays_inside_the_query_budget_with_10000_notifications() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repos = [
        f.create(f.alice, "one", Visibility::Public).await.id,
        f.create(f.alice, "two", Visibility::Public).await.id,
        f.create(f.alice, "three", Visibility::Public).await.id,
    ];
    insert_many(&f, &repos, f.alice, 10_000).await;
    let bound = Duration::from_millis(500);

    let (counts, queries) =
        count_queries(notifications::get_notification_counts(f.ctx(), &alice, false)).await;
    let counts = counts.unwrap();
    assert_eq!(counts.unread, 8_000);
    assert!(queries <= 1, "counts: {queries} queries");
    let started = Instant::now();
    let (counts, queries) =
        count_queries(notifications::get_notification_counts(f.ctx(), &alice, true)).await;
    assert_eq!(counts.unwrap().repositories.len(), 3);
    assert!(queries <= 2, "counts by repository: {queries} queries");
    assert!(started.elapsed() < bound, "counts: {:?}", started.elapsed());

    let filters = [
        ("unread", NotificationFilter::default()),
        (
            "all",
            NotificationFilter {
                state: NotificationState::All,
                ..Default::default()
            },
        ),
        (
            "read",
            NotificationFilter {
                state: NotificationState::Read,
                ..Default::default()
            },
        ),
        (
            "repository",
            NotificationFilter {
                repository: Some(RepoRef::name("alice", "two")),
                ..Default::default()
            },
        ),
        (
            "kind",
            NotificationFilter {
                kind: Some("issue.comment_created".into()),
                state: NotificationState::All,
                ..Default::default()
            },
        ),
    ];
    for (name, filter) in filters {
        let started = Instant::now();
        let (page, queries) = count_queries(notifications::list_notifications(
            f.ctx(),
            &alice,
            filter.clone(),
            PageRequest::first().with_limit(100),
        ))
        .await;
        let page = page.unwrap();
        assert_eq!(page.items.len(), 100, "{name}");
        assert!(queries <= 3, "{name}: {queries} queries");
        assert!(started.elapsed() < bound, "{name}: {:?}", started.elapsed());
        // Deep in the list: the cursor, not an offset.
        let started = Instant::now();
        let (next, queries) = count_queries(notifications::list_notifications(
            f.ctx(),
            &alice,
            filter,
            PageRequest::after(page.next_cursor.unwrap()).with_limit(100),
        ))
        .await;
        assert_eq!(next.unwrap().items.len(), 100, "{name} next");
        assert!(queries <= 3, "{name} next: {queries} queries");
        assert!(started.elapsed() < bound, "{name} next: {:?}", started.elapsed());
    }

    let started = Instant::now();
    let (marked, queries) = count_queries(notifications::mark_notifications_read(
        f.ctx(),
        &alice,
        MarkRead::Repository(RepoRef::name("alice", "one")),
    ))
    .await;
    assert!(marked.unwrap() > 0);
    assert!(queries <= 5, "mark repository: {queries} queries");
    let (marked, queries) = count_queries(notifications::mark_notifications_read(
        f.ctx(),
        &alice,
        MarkRead::Before(f.ctx().now()),
    ))
    .await;
    assert!(marked.unwrap() > 0);
    assert!(queries <= 4, "mark all: {queries} queries");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(unread(&f, f.alice).await, 0);
}
