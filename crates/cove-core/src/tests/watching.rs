//! Watching and subscriptions (E13.1): the services without the fan-out. The table of who is notified by
//! which event is `notifications/rules.rs`; the fan-out and the inbox are tested in `notifications.rs`.

use super::repos::{Fixture, token, user};
use super::repos_access::{collaborate, make_user};
use crate::issues::{self, CreateIssue, IssueRef};
use crate::notifications::{self, SubscriptionState, WatchLevel};
use crate::repos::{Role, Visibility};
use crate::{Actor, Error, PageRequest, codes};

async fn open(f: &Fixture, actor: &Actor, repo: crate::RepoId) -> i64 {
    let input = CreateIssue {
        repo: repo.into(),
        title: "Crash".to_owned(),
        body: String::new(),
    };
    issues::create_issue(f.ctx(), actor, input).await.unwrap().number
}

#[tokio::test]
async fn a_repository_watch_has_three_levels_and_participating_is_the_default() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let bob = user(f.bob, false);
    let alice = user(f.alice, false);

    let status = notifications::get_repository_watch(f.ctx(), &bob, repo.id.into())
        .await
        .unwrap();
    assert_eq!((status.level, status.watchers), (WatchLevel::Participating, 0));
    assert_eq!((status.owner.as_str(), status.name.as_str()), ("alice", "demo"));

    let status = notifications::set_repository_watch(f.ctx(), &bob, repo.id.into(), WatchLevel::All)
        .await
        .unwrap();
    assert_eq!((status.level, status.watchers), (WatchLevel::All, 1));
    // Setting it again changes nothing; the owner is a second watcher; ignoring does not count.
    notifications::set_repository_watch(f.ctx(), &bob, repo.id.into(), WatchLevel::All)
        .await
        .unwrap();
    let status = notifications::set_repository_watch(f.ctx(), &alice, repo.id.into(), WatchLevel::All)
        .await
        .unwrap();
    assert_eq!(status.watchers, 2);
    let status = notifications::set_repository_watch(f.ctx(), &alice, repo.id.into(), WatchLevel::Ignoring)
        .await
        .unwrap();
    assert_eq!((status.level, status.watchers), (WatchLevel::Ignoring, 1));
    let status =
        notifications::set_repository_watch(f.ctx(), &bob, repo.id.into(), WatchLevel::Participating)
            .await
            .unwrap();
    assert_eq!((status.level, status.watchers), (WatchLevel::Participating, 0));
    assert_eq!(
        notifications::get_repository_watch(f.ctx(), &bob, repo.id.into())
            .await
            .unwrap()
            .level,
        WatchLevel::Participating
    );
    // The names of the levels.
    for level in [WatchLevel::All, WatchLevel::Participating, WatchLevel::Ignoring] {
        assert_eq!(WatchLevel::parse(level.as_str()), Some(level));
    }
    assert_eq!(WatchLevel::parse("everything"), None);
}

#[tokio::test]
async fn the_list_of_watched_repositories_is_paged_filtered_and_limited_to_what_may_be_read() {
    let f = Fixture::new().await;
    let bob = user(f.bob, false);
    let mut ids = Vec::new();
    for name in ["a", "b", "c"] {
        ids.push(f.create(f.alice, name, Visibility::Public).await.id);
    }
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    collaborate(&f, secret.id, f.bob, Role::Read).await;
    for (id, level) in ids
        .iter()
        .zip([WatchLevel::All, WatchLevel::Ignoring, WatchLevel::All])
    {
        notifications::set_repository_watch(f.ctx(), &bob, (*id).into(), level)
            .await
            .unwrap();
    }
    notifications::set_repository_watch(f.ctx(), &bob, secret.id.into(), WatchLevel::All)
        .await
        .unwrap();

    let first =
        notifications::list_watched_repositories(f.ctx(), &bob, None, PageRequest::first().with_limit(3))
            .await
            .unwrap();
    assert_eq!(
        first.items.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
    let second = notifications::list_watched_repositories(
        f.ctx(),
        &bob,
        None,
        PageRequest::after(first.next_cursor.unwrap()).with_limit(3),
    )
    .await
    .unwrap();
    assert_eq!(
        second.items.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(),
        ["secret"]
    );
    let only_all =
        notifications::list_watched_repositories(f.ctx(), &bob, Some(WatchLevel::All), PageRequest::first())
            .await
            .unwrap();
    assert_eq!(only_all.items.len(), 3);
    let ignoring = notifications::list_watched_repositories(
        f.ctx(),
        &bob,
        Some(WatchLevel::Ignoring),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(
        ignoring.items.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(),
        ["b"]
    );
    assert_eq!(
        notifications::list_watched_repositories(
            f.ctx(),
            &bob,
            Some(WatchLevel::Participating),
            PageRequest::first()
        )
        .await
        .unwrap_err(),
        Error::invalid("level", codes::INVALID)
    );

    // Bob loses the private repository: it is not listed any more.
    {
        let mut tx = f.t.store.write().await.unwrap();
        cove_store::collaborators::delete(&mut tx, secret.id, f.bob)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let all = notifications::list_watched_repositories(f.ctx(), &bob, None, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(all.items.len(), 3);
}

#[tokio::test]
async fn watching_needs_sign_in_the_scope_and_a_repository_the_user_may_read() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "secret", Visibility::Private).await;
    let public = f.create(f.alice, "demo", Visibility::Public).await;
    let carol = make_user(&f, "carol").await;
    let carol_actor = user(carol, false);

    assert_eq!(
        notifications::set_repository_watch(f.ctx(), &carol_actor, repo.id.into(), WatchLevel::All)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        notifications::get_repository_watch(f.ctx(), &carol_actor, repo.id.into())
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        notifications::set_repository_watch(f.ctx(), &Actor::Anonymous, public.id.into(), WatchLevel::All)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        notifications::set_repository_watch(f.ctx(), &Actor::System, public.id.into(), WatchLevel::All)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    let reader = token(carol, false, "read:notification,read:repository", None, true);
    let writer = token(carol, false, "write:notification,read:repository", None, false);
    let other = token(carol, false, "write:repository", None, false);
    assert!(
        notifications::get_repository_watch(f.ctx(), &reader, public.id.into())
            .await
            .is_ok()
    );
    assert_eq!(
        notifications::set_repository_watch(f.ctx(), &reader, public.id.into(), WatchLevel::All)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert!(
        notifications::set_repository_watch(f.ctx(), &writer, public.id.into(), WatchLevel::All)
            .await
            .is_ok()
    );
    assert_eq!(
        notifications::get_repository_watch(f.ctx(), &other, public.id.into())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
}

#[tokio::test]
async fn a_subscription_follows_or_mutes_an_issue_and_says_whether_a_comment_would_notify() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    let n = open(&f, &alice, repo.id).await;
    let at = IssueRef::new(repo.id, n);

    let none = notifications::get_issue_subscription(f.ctx(), &bob, at.clone())
        .await
        .unwrap();
    assert_eq!(
        (
            none.state,
            none.source.clone(),
            none.watch,
            none.notified,
            none.subscribers
        ),
        (
            SubscriptionState::NotFollowing,
            None,
            WatchLevel::Participating,
            false,
            0
        )
    );

    let following = notifications::set_issue_subscription(f.ctx(), &bob, at.clone(), true)
        .await
        .unwrap();
    assert_eq!(
        (
            following.state,
            following.source.as_deref(),
            following.notified,
            following.subscribers
        ),
        (SubscriptionState::Following, Some("manual"), true, 1)
    );

    // Muted beats watching everything.
    notifications::set_repository_watch(f.ctx(), &bob, repo.id.into(), WatchLevel::All)
        .await
        .unwrap();
    let muted = notifications::set_issue_subscription(f.ctx(), &bob, at.clone(), false)
        .await
        .unwrap();
    assert_eq!(
        (muted.state, muted.notified, muted.subscribers),
        (SubscriptionState::Muted, false, 0)
    );
    notifications::set_repository_watch(f.ctx(), &bob, repo.id.into(), WatchLevel::Participating)
        .await
        .unwrap();

    // Watching everything notifies about threads without a subscription.
    let carol = make_user(&f, "carol").await;
    let carol_actor = user(carol, false);
    notifications::set_repository_watch(f.ctx(), &carol_actor, repo.id.into(), WatchLevel::All)
        .await
        .unwrap();
    let watching = notifications::get_issue_subscription(f.ctx(), &carol_actor, at.clone())
        .await
        .unwrap();
    assert_eq!(
        (watching.state, watching.notified),
        (SubscriptionState::NotFollowing, true)
    );
    notifications::set_repository_watch(f.ctx(), &carol_actor, repo.id.into(), WatchLevel::Ignoring)
        .await
        .unwrap();
    notifications::set_issue_subscription(f.ctx(), &carol_actor, at.clone(), true)
        .await
        .unwrap();
    assert!(
        !notifications::get_issue_subscription(f.ctx(), &carol_actor, at.clone())
            .await
            .unwrap()
            .notified
    );

    assert_eq!(
        notifications::get_issue_subscription(f.ctx(), &bob, IssueRef::new(repo.id, 99))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        notifications::set_issue_subscription(f.ctx(), &Actor::Anonymous, at, true)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
}
