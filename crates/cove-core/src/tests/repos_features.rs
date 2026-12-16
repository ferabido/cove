//! Repository features (E05.22) and the instance's repository limits (E14.14).

use super::repos::{Fixture, invalid, user};
use crate::events::Event;
use crate::instance::{self, LIMIT_MB_MAX, UpdateInstanceSettings};
use crate::repos::{
    self, CreateRepository, RepoRef, UpdateRepositoryFeatures, Visibility, get_repository_features,
    update_repository_features,
};
use crate::{Actor, Error, codes, issues, pulls};

async fn set(
    f: &Fixture,
    repo: RepoRef,
    actor: &Actor,
    input: UpdateRepositoryFeatures,
) -> Result<crate::repos::RepositoryFeatures, Error> {
    update_repository_features(f.ctx(), actor, repo, input).await
}

#[tokio::test]
async fn a_repository_starts_with_every_unit_on() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    assert!(!repo.is_template);
    let features = get_repository_features(f.ctx(), &user(f.bob, false), repo.id.into())
        .await
        .unwrap();
    assert!(features.issues_enabled && features.pull_requests_enabled);
    assert!(features.releases_enabled && features.wiki_enabled);
    assert!(!features.is_template);
    assert_eq!(features.size_limit_mb, 0);
    // A private repository is not found for a stranger.
    let private = f.create(f.alice, "secret", Visibility::Private).await;
    assert_eq!(
        get_repository_features(f.ctx(), &user(f.bob, false), private.id.into()).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn admins_of_the_repository_switch_units_and_the_template_flag() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let off = UpdateRepositoryFeatures {
        wiki_enabled: Some(false),
        releases_enabled: Some(false),
        is_template: Some(true),
        ..Default::default()
    };
    // Whoever may not administer the repository is refused, and nothing changes.
    assert_eq!(
        set(&f, repo.id.into(), &bob, off.clone()).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        set(&f, repo.id.into(), &Actor::Anonymous, off.clone()).await,
        Err(Error::Unauthenticated)
    );
    f.take_events();
    let features = set(&f, repo.id.into(), &alice, off.clone()).await.unwrap();
    assert!(!features.wiki_enabled && !features.releases_enabled && features.is_template);
    assert!(features.issues_enabled, "left out: unchanged");
    match &f.take_events()[..] {
        [envelope] => match &envelope.event {
            Event::RepositoryUpdated(event) => {
                assert_eq!(event.changed, ["releases_enabled", "wiki_enabled", "is_template"]);
            }
            other => panic!("unexpected {other:?}"),
        },
        other => panic!("unexpected {other:?}"),
    }
    // Again: nothing changes, nothing is published.
    set(&f, repo.id.into(), &alice, off).await.unwrap();
    assert!(f.take_events().is_empty());
    let shown = repos::get_repository(f.ctx(), &bob, repo.id.into())
        .await
        .unwrap();
    assert!(shown.is_template);
}

#[tokio::test]
async fn a_unit_switched_off_is_absent_from_the_services() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let kept = issues::create_issue(
        f.ctx(),
        &bob,
        issues::CreateIssue {
            repo: repo.id.into(),
            title: "Kept".to_owned(),
            body: String::new(),
        },
    )
    .await
    .unwrap();
    let at = issues::IssueRef::new(repo.id, kept.number);
    let off = UpdateRepositoryFeatures {
        issues_enabled: Some(false),
        pull_requests_enabled: Some(false),
        ..Default::default()
    };
    set(&f, repo.id.into(), &alice, off).await.unwrap();
    for actor in [&alice, &bob, &Actor::System, &Actor::Anonymous] {
        assert_eq!(
            issues::issues_enabled(f.ctx(), actor, repo.id.into())
                .await
                .map(|_| ()),
            Ok(()),
            "asking whether the unit is on still works"
        );
        assert_eq!(
            issues::issues_enabled(f.ctx(), actor, repo.id.into()).await,
            Ok(false)
        );
        assert_eq!(
            pulls::pull_requests_enabled(f.ctx(), actor, repo.id.into()).await,
            Ok(false)
        );
        assert_eq!(
            issues::get_issue(f.ctx(), actor, at.clone()).await.map(|_| ()),
            Err(Error::NotFound),
            "issues are not found for {actor:?}"
        );
    }
    // On again: the services answer.
    let on = UpdateRepositoryFeatures {
        issues_enabled: Some(true),
        ..Default::default()
    };
    set(&f, repo.id.into(), &alice, on).await.unwrap();
    assert_eq!(issues::get_issue(f.ctx(), &bob, at).await.unwrap().title, "Kept");
}

#[tokio::test]
async fn only_instance_administrators_set_the_size_limit_of_a_repository() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let admin = user(f.admin, true);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let limit = |mb| UpdateRepositoryFeatures {
        size_limit_mb: Some(mb),
        ..Default::default()
    };
    assert_eq!(
        set(&f, repo.id.into(), &alice, limit(50)).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        set(&f, repo.id.into(), &admin, limit(LIMIT_MB_MAX + 1)).await,
        Err(invalid(&[("size_limit_mb", codes::OUT_OF_RANGE)]))
    );
    assert_eq!(
        set(&f, repo.id.into(), &admin, limit(50))
            .await
            .unwrap()
            .size_limit_mb,
        50
    );
    // The owner reads it, and cannot lift it.
    let shown = get_repository_features(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(shown.size_limit_mb, 50);
    assert_eq!(
        set(&f, repo.id.into(), &alice, limit(0)).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        set(&f, repo.id.into(), &Actor::System, limit(0))
            .await
            .unwrap()
            .size_limit_mb,
        0
    );
}

async fn limit_repositories(f: &Fixture, max: u32) {
    instance::update_instance_settings(
        f.ctx(),
        &Actor::System,
        UpdateInstanceSettings {
            max_repositories_per_user: Some(max),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_user_may_own_only_so_many_repositories() {
    let f = Fixture::new().await;
    limit_repositories(&f, 2).await;
    let alice = user(f.alice, false);
    let make = |actor: &Actor, name: &str, owner: Option<&str>| {
        let input = CreateRepository {
            name: name.to_owned(),
            owner: owner.map(|o| o.to_owned().into()),
            ..Default::default()
        };
        let actor = actor.clone();
        let ctx = f.ctx().clone();
        async move { repos::create_repository(&ctx, &actor, input).await.map(|_| ()) }
    };
    make(&alice, "one", None).await.unwrap();
    make(&alice, "two", None).await.unwrap();
    assert_eq!(
        make(&alice, "three", None).await,
        Err(Error::conflict(codes::LIMIT_REACHED))
    );
    // Bob counts on his own.
    make(&user(f.bob, false), "mine", None).await.unwrap();
    // Administrators and System are not limited, and the limit can be lifted or raised.
    make(&Actor::System, "x", Some("alice")).await.unwrap();
    make(&user(f.admin, true), "y", Some("alice")).await.unwrap();
    limit_repositories(&f, 0).await;
    make(&alice, "three", None).await.unwrap();
    limit_repositories(&f, 4).await;
    assert_eq!(
        make(&alice, "four", None).await,
        Err(Error::conflict(codes::LIMIT_REACHED))
    );
    // Deleting makes room again.
    let first = RepoRef::name("alice", "one");
    repos::delete_repository(f.ctx(), &alice, first).await.unwrap();
    limit_repositories(&f, 5).await;
    make(&alice, "four", None).await.unwrap();
}
