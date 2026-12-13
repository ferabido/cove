//! Repository settings (E05.6): redirects of old names, the visibility change with its preview and
//! confirmation, and the archive. The default branch in `HEAD` is tested with the update in `repos.rs`.

use std::time::Duration;

use cove_store::count_queries;

use super::T0;
use super::repos::{Fixture, invalid, token, user};
use super::repos_access::{collaborate, make_user};
use crate::events::Event;
use crate::instance::{self, UpdateInstanceSettings};
use crate::repos::{
    self, Audience, ChangeVisibility, RepoRef, Repository, Role, UpdateRepository, Visibility,
    VisibilityChange,
};
use crate::tokens::{self, CreateToken};
use crate::{Actor, Error, RepoId, Scopes, UserId, codes};

async fn rename(f: &Fixture, repo: impl Into<RepoRef>, name: &str) -> Repository {
    let input = UpdateRepository {
        name: Some(name.to_owned()),
        ..UpdateRepository::of(repo)
    };
    repos::update_repository(f.ctx(), &Actor::System, input)
        .await
        .unwrap()
}

/// The full name `owner/name` leads to, or the error.
async fn resolve(f: &Fixture, actor: &Actor, owner: &str, name: &str) -> Result<String, Error> {
    repos::get_repository(f.ctx(), actor, RepoRef::name(owner, name))
        .await
        .map(|repo| repo.full_name)
}

async fn preview(
    f: &Fixture,
    actor: &Actor,
    repo: RepoId,
    to: Visibility,
) -> Result<VisibilityChange, Error> {
    repos::preview_visibility_change(f.ctx(), actor, repo.into(), to).await
}

async fn change(
    f: &Fixture,
    actor: &Actor,
    repo: RepoId,
    to: Visibility,
    confirm: &str,
) -> Result<Repository, Error> {
    let input = ChangeVisibility {
        repo: repo.into(),
        visibility: to,
        confirm: confirm.to_owned(),
    };
    repos::change_visibility(f.ctx(), actor, input).await
}

async fn set_require_sign_in(f: &Fixture, on: bool) {
    let input = UpdateInstanceSettings {
        require_sign_in: Some(on),
        ..Default::default()
    };
    instance::update_instance_settings(f.ctx(), &Actor::System, input)
        .await
        .unwrap();
}

/// A token of `user` restricted to `repo`, made by `System`.
async fn restricted_token(f: &Fixture, user: UserId, name: &str, repo: RepoId, expires_in: Option<u64>) {
    let input = CreateToken {
        user: Some(user.into()),
        name: name.to_owned(),
        scopes: Scopes::parse("read:repository").unwrap(),
        expires_at: expires_in.map(|secs| f.ctx().now().checked_add(Duration::from_secs(secs)).unwrap()),
        repositories: Some(vec![repo]),
        ..Default::default()
    };
    tokens::create_token(f.ctx(), &Actor::System, input)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------------------------------
// Rename and redirects

#[tokio::test]
async fn the_old_name_resolves_after_a_rename_and_a_chain_of_renames() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "first", Visibility::Public).await;
    let system = Actor::System;

    rename(&f, repo.id, "second").await;
    let (found, queries) = count_queries(resolve(&f, &system, "alice", "First")).await;
    assert_eq!(found.unwrap(), "alice/second", "the output has the current name");
    assert!(queries <= 1, "{queries} queries");

    // A chain: both old names lead to the current one.
    rename(&f, RepoRef::name("alice", "first"), "third").await;
    for old in ["first", "second", "third"] {
        assert_eq!(
            resolve(&f, &system, "alice", old).await.unwrap(),
            "alice/third",
            "{old}"
        );
    }
    // Every service that takes owner/name follows it, the commands too.
    let input = UpdateRepository {
        description: Some("found by an old name".into()),
        ..UpdateRepository::of(RepoRef::name("ALICE", "second"))
    };
    let updated = repos::update_repository(f.ctx(), &user(f.alice, false), input)
        .await
        .unwrap();
    assert_eq!(
        (updated.id, updated.description.as_str()),
        (repo.id, "found by an old name")
    );

    // Renaming back to an old name works; the name it leaves leads to it now.
    rename(&f, repo.id, "First").await;
    for old in ["first", "second", "third"] {
        assert_eq!(
            resolve(&f, &system, "alice", old).await.unwrap(),
            "alice/First",
            "{old}"
        );
    }
    // A change of case only leaves nothing behind.
    rename(&f, repo.id, "first").await;
    assert_eq!(
        resolve(&f, &system, "alice", "FIRST").await.unwrap(),
        "alice/first"
    );

    // Redirects are per owner.
    assert_eq!(resolve(&f, &system, "bob", "second").await, Err(Error::NotFound));
}

#[tokio::test]
async fn an_old_name_stops_resolving_once_it_is_reused() {
    let f = Fixture::new().await;
    let system = Actor::System;
    let old = f.create(f.alice, "a", Visibility::Public).await;
    rename(&f, old.id, "b").await;
    rename(&f, old.id, "c").await;

    // A new repository takes the name `a`.
    let new = f.create(f.alice, "a", Visibility::Public).await;
    assert_ne!(new.id, old.id);
    let got = repos::get_repository(f.ctx(), &system, RepoRef::name("alice", "a"))
        .await
        .unwrap();
    assert_eq!(got.id, new.id);
    // Another repository is renamed to `b`.
    let other = f.create(f.alice, "other", Visibility::Public).await;
    rename(&f, other.id, "b").await;
    let got = repos::get_repository(f.ctx(), &system, RepoRef::name("alice", "b"))
        .await
        .unwrap();
    assert_eq!(got.id, other.id);
    // The old name of `other` leads to it; `c` is still the first repository.
    assert_eq!(resolve(&f, &system, "alice", "other").await.unwrap(), "alice/b");
    assert_eq!(resolve(&f, &system, "alice", "c").await.unwrap(), "alice/c");

    // Deleting a repository drops its redirects.
    repos::delete_repository(f.ctx(), &system, old.id.into())
        .await
        .unwrap();
    assert_eq!(resolve(&f, &system, "alice", "c").await, Err(Error::NotFound));
    repos::delete_repository(f.ctx(), &system, other.id.into())
        .await
        .unwrap();
    assert_eq!(resolve(&f, &system, "alice", "other").await, Err(Error::NotFound));
}

#[tokio::test]
async fn an_old_name_of_a_private_repository_reveals_nothing() {
    let f = Fixture::new().await;
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    rename(&f, secret.id, "hidden").await;
    for actor in [Actor::Anonymous, user(f.bob, false)] {
        assert_eq!(
            resolve(&f, &actor, "alice", "secret").await,
            Err(Error::NotFound),
            "{actor:?}"
        );
        let input = UpdateRepository {
            description: Some("x".into()),
            ..UpdateRepository::of(RepoRef::name("alice", "secret"))
        };
        assert_eq!(
            repos::update_repository(f.ctx(), &actor, input).await,
            Err(Error::NotFound),
            "{actor:?}"
        );
    }
    assert_eq!(
        resolve(&f, &user(f.alice, false), "alice", "secret")
            .await
            .unwrap(),
        "alice/hidden"
    );
}

// ---------------------------------------------------------------------------------------------------
// Visibility

#[tokio::test]
async fn a_visibility_change_is_previewed_then_confirmed() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Private).await;
    let alice = user(f.alice, false);
    f.take_events();

    let (previewed, queries) = count_queries(preview(&f, &alice, repo.id, Visibility::Public)).await;
    let previewed = previewed.unwrap();
    assert!(queries <= 1, "{queries} queries");
    assert_eq!(previewed.repository, repo.id);
    assert_eq!(previewed.full_name, "alice/demo");
    assert_eq!(
        (previewed.from, previewed.to),
        (Visibility::Private, Visibility::Public)
    );
    assert_eq!(
        previewed.gains_read,
        [Audience::Anonymous, Audience::SignedInUsers]
    );
    assert!(previewed.loses_read.is_empty());
    assert_eq!(previewed.tokens_losing_access, 0);
    assert_eq!(previewed.confirm.len(), 16);
    // The preview changes nothing.
    let got = repos::get_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(got.visibility, Visibility::Private);
    assert!(f.take_events().is_empty());

    // Without the confirmation of this change, nothing happens.
    assert_eq!(
        change(&f, &alice, repo.id, Visibility::Public, "").await,
        Err(invalid(&[("confirm", codes::REQUIRED)]))
    );
    assert_eq!(
        change(&f, &alice, repo.id, Visibility::Public, "alice/demo").await,
        Err(invalid(&[("confirm", codes::INCORRECT)]))
    );
    let other_repo = f.create(f.alice, "other", Visibility::Private).await;
    assert_eq!(
        change(&f, &alice, other_repo.id, Visibility::Public, &previewed.confirm).await,
        Err(invalid(&[("confirm", codes::INCORRECT)]))
    );
    f.take_events();

    f.t.clock.advance(Duration::from_secs(60));
    let changed = change(&f, &alice, repo.id, Visibility::Public, &previewed.confirm)
        .await
        .unwrap();
    assert_eq!(changed.visibility, Visibility::Public);
    assert!(changed.updated_at > T0);
    assert_eq!(
        resolve(&f, &Actor::Anonymous, "alice", "demo").await.unwrap(),
        "alice/demo"
    );
    let events = f.take_events();
    assert_eq!(events.len(), 1);
    match &events[0].event {
        Event::RepositoryVisibilityChanged(event) => {
            assert_eq!(event.repository, repo.id);
            assert_eq!(event.owner, f.alice);
            assert_eq!(event.name, "demo");
            assert_eq!((event.from, event.to), (Visibility::Private, Visibility::Public));
        }
        other => panic!("unexpected event {other:?}"),
    }

    // A repeat after the success is no error and changes nothing.
    let again = change(&f, &alice, repo.id, Visibility::Public, &previewed.confirm)
        .await
        .unwrap();
    assert_eq!(again.updated_at, changed.updated_at);
    assert!(f.take_events().is_empty());
    let same = preview(&f, &alice, repo.id, Visibility::Public).await.unwrap();
    assert_eq!((same.from, same.to), (Visibility::Public, Visibility::Public));
    assert!(same.gains_read.is_empty() && same.loses_read.is_empty() && same.confirm.is_empty());
}

#[tokio::test]
async fn the_preview_lists_who_loses_access_and_the_tokens_that_stop_working() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let alice = user(f.alice, false);
    // Tokens restricted to the repository: two of bob's (one expires), the owner's and an administrator's.
    restricted_token(&f, f.bob, "one", repo.id, None).await;
    restricted_token(&f, f.bob, "two", repo.id, Some(3600)).await;
    restricted_token(&f, f.alice, "mine", repo.id, None).await;
    restricted_token(&f, f.admin, "admin", repo.id, None).await;

    let previewed = preview(&f, &alice, repo.id, Visibility::Private).await.unwrap();
    assert!(previewed.gains_read.is_empty());
    assert_eq!(
        previewed.loses_read,
        [Audience::Anonymous, Audience::SignedInUsers]
    );
    assert_eq!(previewed.tokens_losing_access, 2);

    // An expired token does not count; a preview after time has passed is still confirmable.
    f.t.clock.advance(Duration::from_secs(7200));
    let later = preview(&f, &alice, repo.id, Visibility::Private).await.unwrap();
    assert_eq!(later.tokens_losing_access, 1);
    assert_eq!(later.confirm, previewed.confirm);

    // With "require sign-in", anonymous visitors read nothing anyway; the earlier confirmation is stale.
    set_require_sign_in(&f, true).await;
    let closed = preview(&f, &alice, repo.id, Visibility::Private).await.unwrap();
    assert_eq!(closed.loses_read, [Audience::SignedInUsers]);
    assert_ne!(closed.confirm, previewed.confirm);
    assert_eq!(
        change(&f, &alice, repo.id, Visibility::Private, &previewed.confirm).await,
        Err(invalid(&[("confirm", codes::INCORRECT)]))
    );
    let changed = change(&f, &alice, repo.id, Visibility::Private, &closed.confirm)
        .await
        .unwrap();
    assert_eq!(changed.visibility, Visibility::Private);
    assert_eq!(
        resolve(&f, &user(f.bob, false), "alice", "demo").await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn the_preview_knows_every_visibility_and_spares_the_collaborators() {
    use Audience::{Anonymous as A, SignedInUsers as S};
    use Visibility::{Internal, Private, Public};
    let f = Fixture::new().await;
    let carol = make_user(&f, "carol").await;
    let alice = user(f.alice, false);
    // (from, to, gains, loses, tokens losing access): Bob collaborates (read) and has a token restricted to
    // the repository, which keeps working; Carol has one too where she can read the repository, and it
    // stops working when signed-in users lose access.
    /// From, to, who gains, who loses, tokens losing access.
    type Case = (
        Visibility,
        Visibility,
        &'static [Audience],
        &'static [Audience],
        u64,
    );
    let cases: [Case; 6] = [
        (Public, Internal, &[], &[A], 0),
        (Public, Private, &[], &[A, S], 1),
        (Internal, Public, &[A], &[], 0),
        (Internal, Private, &[], &[S], 1),
        (Private, Internal, &[S], &[], 0),
        (Private, Public, &[A, S], &[], 0),
    ];
    for require_sign_in in [false, true] {
        set_require_sign_in(&f, require_sign_in).await;
        for (n, (from, to, gains, loses, tokens)) in cases.into_iter().enumerate() {
            let name = format!("r{n}-{require_sign_in}");
            let repo = f.create(f.alice, &name, from).await;
            collaborate(&f, repo.id, f.bob, Role::Read).await;
            restricted_token(&f, f.bob, &name, repo.id, None).await;
            if from != Private {
                restricted_token(&f, carol, &name, repo.id, None).await;
            }
            let previewed = preview(&f, &alice, repo.id, to).await.unwrap();
            // Anonymous visitors read nothing while the instance requires signing in.
            let without_anonymous = |audiences: &[Audience]| -> Vec<Audience> {
                audiences
                    .iter()
                    .copied()
                    .filter(|audience| !require_sign_in || *audience != A)
                    .collect()
            };
            assert_eq!(
                (
                    previewed.from,
                    previewed.to,
                    previewed.gains_read.clone(),
                    previewed.loses_read.clone(),
                    previewed.tokens_losing_access
                ),
                (
                    from,
                    to,
                    without_anonymous(gains),
                    without_anonymous(loses),
                    tokens
                ),
                "{from:?} -> {to:?}, sign-in {require_sign_in}"
            );
            // The change does what the preview said: the collaborator keeps reading, Carol reads exactly
            // when signed-in users without a role do.
            change(&f, &alice, repo.id, to, &previewed.confirm).await.unwrap();
            assert!(resolve(&f, &user(f.bob, false), "alice", &name).await.is_ok());
            assert_eq!(
                resolve(&f, &user(carol, false), "alice", &name).await.is_ok(),
                to != Private,
                "{from:?} -> {to:?}"
            );
            assert_eq!(
                resolve(&f, &Actor::Anonymous, "alice", &name).await.is_ok(),
                to == Public && !require_sign_in,
                "{from:?} -> {to:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_confirmation_is_stale_after_another_change() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Private).await;
    let alice = user(f.alice, false);
    let previewed = preview(&f, &alice, repo.id, Visibility::Public).await.unwrap();
    // Renamed in between (in the same millisecond: the name is part of the confirmation too).
    rename(&f, repo.id, "renamed").await;
    assert_eq!(
        change(&f, &alice, repo.id, Visibility::Public, &previewed.confirm).await,
        Err(invalid(&[("confirm", codes::INCORRECT)]))
    );
    // A description changed later.
    let fresh = preview(&f, &alice, repo.id, Visibility::Public).await.unwrap();
    f.t.clock.advance(Duration::from_secs(1));
    let input = UpdateRepository {
        description: Some("new".into()),
        ..UpdateRepository::of(repo.id)
    };
    repos::update_repository(f.ctx(), &alice, input).await.unwrap();
    assert_eq!(
        change(&f, &alice, repo.id, Visibility::Public, &fresh.confirm).await,
        Err(invalid(&[("confirm", codes::INCORRECT)]))
    );
}

#[tokio::test]
async fn only_administrators_of_the_repository_change_its_visibility() {
    let f = Fixture::new().await;
    let public = f.create(f.alice, "open", Visibility::Public).await;
    let private = f.create(f.alice, "closed", Visibility::Private).await;
    let owner_preview = preview(&f, &user(f.alice, false), public.id, Visibility::Private)
        .await
        .unwrap();
    for (actor, on_public, on_private) in [
        (Actor::Anonymous, Error::Unauthenticated, Error::NotFound),
        (user(f.bob, false), Error::Forbidden, Error::NotFound),
        (
            token(f.alice, false, "read:repository", None, false),
            Error::Forbidden,
            Error::Forbidden,
        ),
        (
            token(f.alice, false, "all", None, true),
            Error::Forbidden,
            Error::Forbidden,
        ),
        (
            token(f.alice, false, "all", Some(&[RepoId::new(999)]), false),
            Error::NotFound,
            Error::NotFound,
        ),
    ] {
        assert_eq!(
            preview(&f, &actor, public.id, Visibility::Private).await,
            Err(on_public.clone()),
            "{actor:?}"
        );
        assert_eq!(
            change(&f, &actor, public.id, Visibility::Private, &owner_preview.confirm).await,
            Err(on_public),
            "{actor:?}"
        );
        assert_eq!(
            preview(&f, &actor, private.id, Visibility::Public).await,
            Err(on_private.clone()),
            "{actor:?}"
        );
        assert_eq!(
            change(&f, &actor, private.id, Visibility::Public, "x").await,
            Err(on_private),
            "{actor:?}"
        );
    }
    // Administrators and the owner's full token may.
    for actor in [
        user(f.admin, true),
        token(f.alice, false, "write:repository", None, false),
        Actor::System,
    ] {
        let previewed = preview(&f, &actor, private.id, Visibility::Public).await.unwrap();
        change(&f, &actor, private.id, Visibility::Public, &previewed.confirm)
            .await
            .unwrap();
        let previewed = preview(&f, &actor, private.id, Visibility::Private)
            .await
            .unwrap();
        change(&f, &actor, private.id, Visibility::Private, &previewed.confirm)
            .await
            .unwrap();
    }
    assert_eq!(
        preview(&f, &Actor::System, RepoId::new(999), Visibility::Public).await,
        Err(Error::NotFound)
    );
}

// ---------------------------------------------------------------------------------------------------
// Archive

#[tokio::test]
async fn archive_and_unarchive() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    assert!(!repo.archived);
    assert_eq!(repo.archived_at, None);
    let alice = user(f.alice, false);
    f.take_events();
    f.t.clock.advance(Duration::from_secs(60));
    let now = f.ctx().now();

    let archived = repos::archive_repository(f.ctx(), &alice, RepoRef::name("alice", "demo"))
        .await
        .unwrap();
    assert!(archived.archived);
    assert_eq!(archived.archived_at, Some(now));
    assert_eq!(archived.updated_at, now);
    let got = repos::get_repository(f.ctx(), &Actor::Anonymous, repo.id.into())
        .await
        .unwrap();
    assert!(got.archived, "everyone who may read it sees that it is archived");
    let events = f.take_events();
    assert_eq!(events.len(), 1);
    match &events[0].event {
        Event::RepositoryArchived(event) => {
            assert_eq!((event.repository, event.owner), (repo.id, f.alice));
            assert_eq!(event.name, "demo");
        }
        other => panic!("unexpected event {other:?}"),
    }
    // Archiving again changes nothing.
    f.t.clock.advance(Duration::from_secs(60));
    let again = repos::archive_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(again.archived_at, Some(now));
    assert!(f.take_events().is_empty());

    let restored = repos::unarchive_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert!(!restored.archived);
    assert_eq!(restored.archived_at, None);
    assert!(matches!(
        f.take_events().as_slice(),
        [envelope] if matches!(envelope.event, Event::RepositoryUnarchived(_))
    ));
    repos::unarchive_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert!(f.take_events().is_empty());
}

#[tokio::test]
async fn the_administrators_keep_the_settings_of_an_archived_repository() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let alice = user(f.alice, false);
    repos::archive_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();

    let input = UpdateRepository {
        name: Some("renamed".into()),
        description: Some("kept for reference".into()),
        website: Some("https://example.com".into()),
        default_branch: Some("trunk".into()),
        ..UpdateRepository::of(repo.id)
    };
    let updated = repos::update_repository(f.ctx(), &alice, input).await.unwrap();
    assert!(updated.archived);
    assert_eq!(updated.full_name, "alice/renamed");
    let previewed = preview(&f, &user(f.admin, true), repo.id, Visibility::Private)
        .await
        .unwrap();
    let changed = change(
        &f,
        &user(f.admin, true),
        repo.id,
        Visibility::Private,
        &previewed.confirm,
    )
    .await
    .unwrap();
    assert!(changed.archived);
    repos::delete_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
}

#[tokio::test]
async fn only_administrators_of_the_repository_archive_it() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    for (actor, error) in [
        (Actor::Anonymous, Error::Unauthenticated),
        (user(f.bob, false), Error::Forbidden),
        (
            token(f.alice, false, "read:repository", None, false),
            Error::Forbidden,
        ),
        (token(f.alice, false, "all", None, true), Error::Forbidden),
        (
            token(f.alice, false, "all", Some(&[RepoId::new(999)]), false),
            Error::NotFound,
        ),
    ] {
        assert_eq!(
            repos::archive_repository(f.ctx(), &actor, repo.id.into()).await,
            Err(error.clone()),
            "{actor:?}"
        );
        assert_eq!(
            repos::unarchive_repository(f.ctx(), &actor, repo.id.into()).await,
            Err(error),
            "{actor:?}"
        );
    }
    assert_eq!(
        repos::archive_repository(f.ctx(), &Actor::System, RepoId::new(999).into()).await,
        Err(Error::NotFound)
    );
    for actor in [user(f.admin, true), Actor::System] {
        assert!(
            repos::archive_repository(f.ctx(), &actor, repo.id.into())
                .await
                .unwrap()
                .archived
        );
        assert!(
            !repos::unarchive_repository(f.ctx(), &actor, repo.id.into())
                .await
                .unwrap()
                .archived
        );
    }
}
