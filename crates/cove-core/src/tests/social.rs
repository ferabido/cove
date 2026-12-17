//! Following users and repository topics (E17.7).

use super::repos::{Fixture, user};
use crate::activity::{self, ActivityFilter};
use crate::discovery::{self, RepositorySearch};
use crate::follows;
use crate::repos::{RepoRef, Visibility};
use crate::topics;
use crate::users::UserRef;
use crate::{Actor, Error, PageRequest};

fn alice() -> UserRef {
    UserRef::Name("alice".into())
}

#[tokio::test]
async fn following_is_idempotent_listed_and_never_of_oneself() {
    let f = Fixture::new().await;
    let (alice_actor, bob) = (user(f.alice, false), user(f.bob, false));
    let first = follows::follow_user(f.ctx(), &bob, alice()).await.unwrap();
    assert_eq!(
        (first.followers, first.following, first.followed_by_actor),
        (1, 0, true)
    );
    let again = follows::follow_user(f.ctx(), &bob, alice()).await.unwrap();
    assert_eq!(again.followers, 1);
    assert!(matches!(
        follows::follow_user(f.ctx(), &bob, UserRef::Name("bob".into())).await,
        Err(Error::Invalid { .. })
    ));
    assert!(matches!(
        follows::follow_user(f.ctx(), &Actor::Anonymous, alice()).await,
        Err(Error::Unauthenticated)
    ));
    assert!(matches!(
        follows::follow_user(f.ctx(), &bob, UserRef::Name("nobody".into())).await,
        Err(Error::NotFound)
    ));
    let followers = follows::list_followers(f.ctx(), &Actor::Anonymous, alice(), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(followers.items.len(), 1);
    assert_eq!(followers.items[0].name, "bob");
    let following = follows::list_following(
        f.ctx(),
        &alice_actor,
        UserRef::Name("bob".into()),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(following.items[0].name, "alice");
    let state = follows::get_follow_state(f.ctx(), &alice_actor, alice())
        .await
        .unwrap();
    assert_eq!((state.followers, state.followed_by_actor), (1, false));
    let gone = follows::unfollow_user(f.ctx(), &bob, alice()).await.unwrap();
    assert_eq!((gone.followers, gone.followed_by_actor), (0, false));
    follows::unfollow_user(f.ctx(), &bob, alice()).await.unwrap();
}

#[tokio::test]
async fn the_dashboard_shows_what_followed_users_did_within_their_visibility() {
    let f = Fixture::new().await;
    let bob = user(f.bob, false);
    f.create(f.alice, "open", Visibility::Public).await;
    f.create(f.alice, "closed", Visibility::Private).await;
    let ctx = f.ctx();
    let feed = |actor: Actor| async move {
        activity::list_dashboard_activity(ctx, &actor, ActivityFilter::default(), PageRequest::first())
            .await
            .unwrap()
            .items
            .len()
    };
    assert_eq!(feed(bob.clone()).await, 0);
    follows::follow_user(f.ctx(), &bob, alice()).await.unwrap();
    assert_eq!(feed(bob).await, 1, "the private repository's action stays hidden");
}

#[tokio::test]
async fn topics_are_normalized_set_by_admins_and_found_by_search() {
    let f = Fixture::new().await;
    let (alice_actor, bob) = (user(f.alice, false), user(f.bob, false));
    let open = f.create(f.alice, "open", Visibility::Public).await.id;
    let closed = f.create(f.alice, "closed", Visibility::Private).await.id;
    let set = topics::set_repository_topics(
        f.ctx(),
        &alice_actor,
        RepoRef::Id(open),
        vec![" Rust ".into(), "cli".into(), "rust".into()],
    )
    .await
    .unwrap();
    assert_eq!(set, ["cli", "rust"]);
    topics::set_repository_topics(
        f.ctx(),
        &alice_actor,
        RepoRef::Id(closed),
        vec!["rust".into(), "secret-stuff".into()],
    )
    .await
    .unwrap();
    for bad in ["has space", "-dash", "x".repeat(36).as_str(), "ümlaut", ""] {
        assert!(
            matches!(
                topics::set_repository_topics(f.ctx(), &alice_actor, RepoRef::Id(open), vec![bad.into()])
                    .await,
                Err(Error::Invalid { .. })
            ),
            "{bad:?}"
        );
    }
    let too_many: Vec<String> = (0..26).map(|n| format!("t{n}")).collect();
    assert!(
        topics::set_repository_topics(f.ctx(), &alice_actor, RepoRef::Id(open), too_many)
            .await
            .is_err()
    );
    // Others read the public topics but cannot change them; the private repository does not exist for them.
    assert_eq!(
        topics::list_repository_topics(f.ctx(), &bob, RepoRef::Id(open))
            .await
            .unwrap(),
        ["cli", "rust"]
    );
    assert!(
        topics::set_repository_topics(f.ctx(), &bob, RepoRef::Id(open), vec!["x".into()])
            .await
            .is_err()
    );
    assert!(matches!(
        topics::list_repository_topics(f.ctx(), &bob, RepoRef::Id(closed)).await,
        Err(Error::NotFound)
    ));
    // The search counts what the viewer may see.
    let ctx = f.ctx();
    let search = |actor: Actor| async move {
        topics::search_topics(ctx, &actor, None, PageRequest::first())
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|t| (t.name, t.repositories))
            .collect::<Vec<_>>()
    };
    assert_eq!(search(bob.clone()).await, [("cli".into(), 1), ("rust".into(), 1)]);
    assert_eq!(
        search(alice_actor.clone()).await,
        [("cli".into(), 1), ("rust".into(), 2), ("secret-stuff".into(), 1)]
    );
    // Discovery by topic.
    let found = |actor: Actor, topic: &str| {
        let topic = topic.to_owned();
        async move {
            discovery::search_repositories(
                ctx,
                &actor,
                RepositorySearch {
                    topic: Some(topic),
                    ..Default::default()
                },
                PageRequest::first(),
            )
            .await
            .unwrap()
            .items
            .len()
        }
    };
    assert_eq!(found(bob, "Rust").await, 1);
    assert_eq!(found(alice_actor, "rust").await, 2);
    // add and remove one.
    let admin = user(f.alice, false);
    let list = topics::add_repository_topic(f.ctx(), &admin, RepoRef::Id(open), "zig")
        .await
        .unwrap();
    assert_eq!(list, ["cli", "rust", "zig"]);
    let list = topics::remove_repository_topic(f.ctx(), &admin, RepoRef::Id(open), "CLI")
        .await
        .unwrap();
    assert_eq!(list, ["rust", "zig"]);
}
