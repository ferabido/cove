//! Stars (E13.6): starring and unstarring, the counter, the stargazers and the starred lists, who sees
//! what, the scopes of tokens and the events.

use std::time::Duration;

use cove_store::stars as store;

use super::repos::{Fixture, token, user};
use super::repos_access::make_user;
use crate::collaborators::{self, AddCollaborator, RemoveCollaborator, Role};
use crate::discovery::{self, RepositorySearch, Sort};
use crate::events::Event;
use crate::repos::{self, RepoRef, Visibility};
use crate::stars::{self, StarState};
use crate::users::{
    self, CreateUser, Password, RequestAccountDeletion, UserRef, purge_deleted_accounts,
    request_account_deletion,
};
use crate::{Actor, Cursor, Error, PageRequest, RepoId, UserId, codes};

const SECOND: Duration = Duration::from_secs(1);

fn by_id(repo: RepoId) -> RepoRef {
    repo.into()
}

async fn star(f: &Fixture, who: UserId, repo: RepoId) -> StarState {
    stars::star_repository(f.ctx(), &user(who, false), by_id(repo))
        .await
        .unwrap()
}

/// The full names of what `viewer` sees in the stars of `of`, page by page with a page size of one.
async fn starred(f: &Fixture, viewer: &Actor, of: UserId) -> Result<Vec<String>, Error> {
    let mut all = Vec::new();
    let mut page = PageRequest::first().with_limit(1);
    loop {
        let got = stars::list_starred_repositories(f.ctx(), viewer, UserRef::Id(of), page).await?;
        all.extend(got.items.into_iter().map(|s| s.repository.full_name));
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(1),
            None => return Ok(all),
        }
    }
}

async fn gazers(f: &Fixture, viewer: &Actor, repo: RepoId) -> Result<Vec<String>, Error> {
    let mut all = Vec::new();
    let mut page = PageRequest::first().with_limit(1);
    loop {
        let got = stars::list_stargazers(f.ctx(), viewer, by_id(repo), page).await?;
        all.extend(got.items.into_iter().map(|s| s.name));
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(1),
            None => return Ok(all),
        }
    }
}

async fn rows_and_counter(f: &Fixture, repo: RepoId) -> (i64, i64) {
    (
        store::count_rows(f.ctx().store().reader(), repo).await.unwrap(),
        store::count(f.ctx().store().reader(), repo).await.unwrap(),
    )
}

#[tokio::test]
async fn starring_and_unstarring_are_idempotent() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "site", Visibility::Public).await;
    f.take_events();

    let first = star(&f, f.bob, repo.id).await;
    assert_eq!(first.star_count, 1);
    assert!(first.starred);
    let again = star(&f, f.bob, repo.id).await;
    assert_eq!(again, first);
    let events = f.take_events();
    assert_eq!(events.len(), 1, "the second star publishes nothing");
    assert_eq!(events[0].event.kind(), "repository.starred");
    match &events[0].event {
        Event::RepositoryStarred(e) => assert_eq!((e.repository, e.user), (repo.id, f.bob)),
        other => panic!("{other:?}"),
    }

    let state = stars::get_star_state(f.ctx(), &user(f.bob, false), by_id(repo.id))
        .await
        .unwrap();
    assert_eq!((state.star_count, state.starred), (1, true));
    let other = stars::get_star_state(f.ctx(), &user(f.alice, false), by_id(repo.id))
        .await
        .unwrap();
    assert_eq!((other.star_count, other.starred), (1, false));
    let anonymous = stars::get_star_state(f.ctx(), &Actor::Anonymous, by_id(repo.id))
        .await
        .unwrap();
    assert_eq!((anonymous.star_count, anonymous.starred), (1, false));
    let shown = repos::get_repository(f.ctx(), &Actor::Anonymous, by_id(repo.id))
        .await
        .unwrap();
    assert_eq!(shown.star_count, 1);

    let removed = stars::unstar_repository(f.ctx(), &user(f.bob, false), by_id(repo.id))
        .await
        .unwrap();
    assert_eq!((removed.star_count, removed.starred), (0, false));
    let removed_again = stars::unstar_repository(f.ctx(), &user(f.bob, false), by_id(repo.id))
        .await
        .unwrap();
    assert_eq!(removed_again, removed);
    let events = f.take_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event.kind(), "repository.unstarred");
    assert_eq!(rows_and_counter(&f, repo.id).await, (0, 0));
}

#[tokio::test]
async fn the_count_is_exact_under_concurrent_stars() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "busy", Visibility::Public).await;
    let mut users = Vec::new();
    for n in 0..10 {
        users.push(make_user(&f, &format!("fan{n}")).await);
    }
    let mut tasks = Vec::new();
    for (n, id) in users.iter().enumerate() {
        // Every user stars twice at once, and the first five also unstar again.
        for _ in 0..2 {
            let ctx = f.ctx().clone();
            let actor = user(*id, false);
            let repo = repo.id;
            tasks.push(tokio::spawn(async move {
                stars::star_repository(&ctx, &actor, by_id(repo)).await.unwrap();
            }));
        }
        if n < 5 {
            let ctx = f.ctx().clone();
            let actor = user(*id, false);
            let repo = repo.id;
            tasks.push(tokio::spawn(async move {
                // Whatever order they run in, the end state per user is one of the two; the counter
                // must match the rows.
                stars::unstar_repository(&ctx, &actor, by_id(repo)).await.unwrap();
            }));
        }
    }
    for task in tasks {
        task.await.unwrap();
    }
    let (rows, counter) = rows_and_counter(&f, repo.id).await;
    assert_eq!(rows, counter);
    assert!(rows >= 5, "the last five users only starred: {rows}");

    // Everyone starred twice at once and nobody unstarred: exactly one star each.
    let other = f.create(f.alice, "quiet", Visibility::Public).await;
    let mut tasks = Vec::new();
    for id in &users {
        for _ in 0..3 {
            let ctx = f.ctx().clone();
            let actor = user(*id, false);
            let repo = other.id;
            tasks.push(tokio::spawn(async move {
                stars::star_repository(&ctx, &actor, by_id(repo)).await.unwrap();
            }));
        }
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(rows_and_counter(&f, other.id).await, (10, 10));
}

#[tokio::test]
async fn who_may_star() {
    let f = Fixture::new().await;
    let public = f.create(f.alice, "site", Visibility::Public).await;
    let secret = f.create(f.alice, "secret", Visibility::Private).await;

    assert_eq!(
        stars::star_repository(f.ctx(), &Actor::Anonymous, by_id(public.id)).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        stars::star_repository(f.ctx(), &Actor::System, by_id(public.id)).await,
        Err(Error::Forbidden)
    );
    // Bob may not read the private repository: it does not exist for him.
    assert_eq!(
        stars::star_repository(f.ctx(), &user(f.bob, false), by_id(secret.id)).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        stars::star_repository(f.ctx(), &user(f.bob, false), RepoRef::name("alice", "nothing")).await,
        Err(Error::NotFound)
    );
    // The owner stars their own private repository; an administrator any.
    assert_eq!(star(&f, f.alice, secret.id).await.star_count, 1);
    assert_eq!(
        stars::star_repository(f.ctx(), &user(f.admin, true), by_id(public.id))
            .await
            .unwrap()
            .star_count,
        1
    );
    // By name, with the case of the name not mattering.
    assert_eq!(
        stars::star_repository(f.ctx(), &user(f.bob, false), RepoRef::name("ALICE", "Site"))
            .await
            .unwrap()
            .star_count,
        2
    );
}

#[tokio::test]
async fn tokens_need_write_user_and_the_right_to_read_the_repository() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "site", Visibility::Public).await;
    let go = |actor: Actor| {
        let ctx = f.ctx().clone();
        async move { stars::star_repository(&ctx, &actor, by_id(repo.id)).await }
    };
    let none = token(f.bob, false, "read:user", None, false);
    assert_eq!(go(none).await, Err(Error::Forbidden));
    // write:user alone cannot read the repository: the token lacks what reading needs.
    let only_user = token(f.bob, false, "write:user", None, false);
    assert_eq!(go(only_user).await, Err(Error::Forbidden));
    let read_only = token(f.bob, false, "all", None, true);
    assert_eq!(go(read_only).await, Err(Error::Forbidden));
    let fine = token(f.bob, false, "write:user,read:repository", None, false);
    assert_eq!(go(fine).await.unwrap().star_count, 1);
    // A token restricted to other repositories does not see this one.
    let elsewhere = f.create(f.alice, "elsewhere", Visibility::Public).await;
    let restricted = token(
        f.bob,
        false,
        "write:user,read:repository",
        Some(&[elsewhere.id]),
        false,
    );
    assert_eq!(go(restricted).await, Err(Error::NotFound));
}

#[tokio::test]
async fn stargazers_are_listed_newest_first_in_pages() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "site", Visibility::Public).await;
    let carol = make_user(&f, "carol").await;
    for who in [f.bob, carol, f.alice] {
        star(&f, who, repo.id).await;
        f.t.clock.advance(SECOND);
    }
    let anonymous = Actor::Anonymous;
    assert_eq!(
        gazers(&f, &anonymous, repo.id).await.unwrap(),
        ["alice", "carol", "bob"]
    );
    // Equal times are ordered by user id, newest id first.
    let tie = f.create(f.alice, "tie", Visibility::Public).await;
    star(&f, f.bob, tie.id).await;
    star(&f, carol, tie.id).await;
    assert_eq!(gazers(&f, &anonymous, tie.id).await.unwrap(), ["carol", "bob"]);

    let page = stars::list_stargazers(
        f.ctx(),
        &anonymous,
        by_id(repo.id),
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.next_cursor.is_some());
    // A cursor of another list, or garbage, is invalid.
    let foreign = stars::list_starred_repositories(
        f.ctx(),
        &anonymous,
        UserRef::Id(f.bob),
        PageRequest::first().with_limit(1),
    )
    .await
    .unwrap()
    .next_cursor
    .unwrap();
    assert_eq!(
        stars::list_stargazers(f.ctx(), &anonymous, by_id(repo.id), PageRequest::after(foreign)).await,
        Err(Error::invalid("cursor", codes::INVALID))
    );
    assert_eq!(
        stars::list_stargazers(
            f.ctx(),
            &anonymous,
            by_id(repo.id),
            PageRequest::after(Cursor::from("nonsense".to_owned()))
        )
        .await,
        Err(Error::invalid("cursor", codes::INVALID))
    );
}

#[tokio::test]
async fn the_stars_of_a_private_repository_are_invisible_to_outsiders() {
    let f = Fixture::new().await;
    let carol = make_user(&f, "carol").await;
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    let open = f.create(f.alice, "open", Visibility::Public).await;
    star(&f, f.alice, secret.id).await;
    f.t.clock.advance(SECOND);
    star(&f, f.alice, open.id).await;

    let outsider = user(carol, false);
    assert_eq!(
        stars::list_stargazers(f.ctx(), &outsider, by_id(secret.id), PageRequest::first()).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        stars::get_star_state(f.ctx(), &outsider, by_id(secret.id)).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        stars::list_stargazers(f.ctx(), &Actor::Anonymous, by_id(secret.id), PageRequest::first()).await,
        Err(Error::NotFound)
    );
    // The list of alice's stars shows the public one to others, both to alice herself and to an
    // administrator.
    assert_eq!(starred(&f, &outsider, f.alice).await.unwrap(), ["alice/open"]);
    assert_eq!(
        starred(&f, &Actor::Anonymous, f.alice).await.unwrap(),
        ["alice/open"]
    );
    assert_eq!(
        starred(&f, &user(f.alice, false), f.alice).await.unwrap(),
        ["alice/open", "alice/secret"]
    );
    assert_eq!(
        starred(&f, &user(f.admin, true), f.alice).await.unwrap(),
        ["alice/open", "alice/secret"]
    );
    // A token that cannot read repositories lists nothing at all.
    assert_eq!(
        stars::list_starred_repositories(
            f.ctx(),
            &token(carol, false, "read:user", None, false),
            UserRef::Id(f.alice),
            PageRequest::first()
        )
        .await,
        Err(Error::Forbidden)
    );
    // Unknown users do not exist.
    assert_eq!(
        stars::list_starred_repositories(
            f.ctx(),
            &outsider,
            UserRef::Name("nobody".into()),
            PageRequest::first()
        )
        .await,
        Err(Error::NotFound)
    );
    // Going private hides a public star from outsiders at once.
    repos::change_visibility(
        f.ctx(),
        &user(f.alice, false),
        repos::ChangeVisibility {
            repo: by_id(open.id),
            visibility: Visibility::Private,
            confirm: repos::preview_visibility_change(
                f.ctx(),
                &user(f.alice, false),
                by_id(open.id),
                Visibility::Private,
            )
            .await
            .unwrap()
            .confirm,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        starred(&f, &outsider, f.alice).await.unwrap(),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn a_user_who_loses_access_no_longer_sees_the_repository_in_their_stars() {
    let f = Fixture::new().await;
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    let alice = user(f.alice, false);
    collaborators::add_collaborator(
        f.ctx(),
        &alice,
        AddCollaborator {
            repo: by_id(secret.id),
            user: f.bob.into(),
            role: Role::Read,
        },
    )
    .await
    .unwrap();
    star(&f, f.bob, secret.id).await;
    let bob = user(f.bob, false);
    assert_eq!(starred(&f, &bob, f.bob).await.unwrap(), ["alice/secret"]);
    assert_eq!(gazers(&f, &bob, secret.id).await.unwrap(), ["bob"]);

    collaborators::remove_collaborator(
        f.ctx(),
        &alice,
        RemoveCollaborator {
            repo: by_id(secret.id),
            user: f.bob.into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(starred(&f, &bob, f.bob).await.unwrap(), Vec::<String>::new());
    assert_eq!(gazers(&f, &bob, secret.id).await, Err(Error::NotFound));
    // Bob cannot reach it any more, not even to take the star back.
    assert_eq!(
        stars::unstar_repository(f.ctx(), &bob, by_id(secret.id)).await,
        Err(Error::NotFound)
    );
    // The star stays and counts; it shows again with the access.
    assert_eq!(rows_and_counter(&f, secret.id).await, (1, 1));
    collaborators::add_collaborator(
        f.ctx(),
        &alice,
        AddCollaborator {
            repo: by_id(secret.id),
            user: f.bob.into(),
            role: Role::Read,
        },
    )
    .await
    .unwrap();
    assert_eq!(starred(&f, &bob, f.bob).await.unwrap(), ["alice/secret"]);
}

#[tokio::test]
async fn starred_lists_are_newest_first_and_one_query() {
    let f = Fixture::new().await;
    let mut ids = Vec::new();
    for n in 0..6 {
        let repo = f.create(f.alice, &format!("r{n}"), Visibility::Public).await;
        star(&f, f.bob, repo.id).await;
        f.t.clock.advance(SECOND);
        ids.push(repo.id);
    }
    let bob = user(f.bob, false);
    let names = starred(&f, &bob, f.bob).await.unwrap();
    assert_eq!(
        names,
        [
            "alice/r5", "alice/r4", "alice/r3", "alice/r2", "alice/r1", "alice/r0"
        ]
    );
    // A page costs one query for the page whatever its size.
    let (page, queries) = cove_store::count_queries(stars::list_starred_repositories(
        f.ctx(),
        &bob,
        UserRef::Id(f.bob),
        PageRequest::first().with_limit(100),
    ))
    .await;
    assert_eq!(page.unwrap().items.len(), 6);
    assert!(queries <= 2, "{queries:?}");
}

#[tokio::test]
async fn repositories_sort_by_stars() {
    let f = Fixture::new().await;
    let carol = make_user(&f, "carol").await;
    f.create(f.alice, "none", Visibility::Public).await;
    let one = f.create(f.alice, "one", Visibility::Public).await;
    let two = f.create(f.alice, "two", Visibility::Public).await;
    star(&f, f.bob, one.id).await;
    star(&f, f.bob, two.id).await;
    star(&f, carol, two.id).await;
    let search = |order| RepositorySearch {
        sort: Sort::Stars,
        order,
        ..Default::default()
    };
    let mut names = Vec::new();
    let mut page = PageRequest::first().with_limit(1);
    loop {
        let got = discovery::search_repositories(f.ctx(), &Actor::Anonymous, search(None), page)
            .await
            .unwrap();
        names.extend(got.items.into_iter().map(|r| (r.name, r.star_count)));
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(1),
            None => break,
        }
    }
    assert_eq!(names, [("two".into(), 2), ("one".into(), 1), ("none".into(), 0)]);
    // Users and organizations have no stars.
    assert_eq!(
        discovery::search_users(
            f.ctx(),
            &Actor::Anonymous,
            discovery::UserSearch {
                sort: Sort::Stars,
                ..Default::default()
            },
            PageRequest::first()
        )
        .await,
        Err(Error::invalid("sort", codes::INVALID))
    );
}

#[tokio::test]
async fn deleting_a_repository_or_an_account_keeps_the_counters_right() {
    let f = Fixture::new().await;
    let carol_input = CreateUser {
        name: "carol".into(),
        email: "carol@example.com".into(),
        password: Some(Password::new("a long test passphrase")),
        ..Default::default()
    };
    let carol = users::create_user(f.ctx(), &Actor::System, carol_input)
        .await
        .unwrap()
        .id;
    let keep = f.create(f.alice, "keep", Visibility::Public).await;
    let gone = f.create(f.alice, "gone", Visibility::Public).await;
    for repo in [keep.id, gone.id] {
        star(&f, carol, repo).await;
        star(&f, f.bob, repo).await;
    }
    assert_eq!(rows_and_counter(&f, keep.id).await, (2, 2));

    // The account goes after its grace period; its stars leave the counters.
    let ask = RequestAccountDeletion::new(UserRef::Name("carol".into()), "carol")
        .password(Some(Password::new("a long test passphrase")));
    request_account_deletion(f.ctx(), &Actor::System, ask)
        .await
        .unwrap();
    f.t.clock.advance(Duration::from_secs(8 * 24 * 3600));
    purge_deleted_accounts(f.ctx(), &Actor::System).await.unwrap();
    assert_eq!(rows_and_counter(&f, keep.id).await, (1, 1));
    assert_eq!(gazers(&f, &Actor::Anonymous, keep.id).await.unwrap(), ["bob"]);

    // A deleted repository takes its stars along.
    repos::delete_repository(f.ctx(), &user(f.alice, false), by_id(gone.id))
        .await
        .unwrap();
    assert_eq!(
        starred(&f, &user(f.bob, false), f.bob).await.unwrap(),
        ["alice/keep"]
    );
    assert_eq!(
        store::count_rows(f.ctx().store().reader(), gone.id)
            .await
            .unwrap(),
        0
    );
}
