//! Discovery (E05.8): what the searches show, how they order and page, and what they cost.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use cove_store::count_queries;
use cove_store::repos::{self as repo_store, NewRepo};
use cove_store::users::{self as user_store, NewUser};

use super::TestCtx;
use super::repos::{Fixture, invalid, token, user};
use super::repos_access::{collaborate, make_user};
use crate::discovery::{
    RepositorySearch, Sort, SortOrder, TEXT_MAX_LEN, UserSearch, search_repositories, search_users,
};
use crate::instance::{self, UpdateInstanceSettings};
use crate::orgs::{self, CreateOrganization, OrgVisibility};
use crate::repos::{self, CreateRepository, RepoRef, Role, Visibility};
use crate::teams::{self, CreateTeam, TeamMemberInput, TeamRepositoryInput, TeamUnits, UnitAccess};
use crate::users::{self, CreateUser, UserRef};
use crate::{Actor, Cursor, Error, PageRequest, UserId, codes};

async fn settings(ctx: &crate::Ctx, input: UpdateInstanceSettings) {
    instance::update_instance_settings(ctx, &Actor::System, input)
        .await
        .unwrap();
}

fn repo_search(text: &str) -> RepositorySearch {
    RepositorySearch {
        text: Some(text.to_owned()),
        ..Default::default()
    }
}

/// Every page of a search, with a small page size.
async fn all_repos(
    f: &Fixture,
    actor: &Actor,
    query: &RepositorySearch,
    limit: u32,
) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    let mut page = PageRequest::first().with_limit(limit);
    loop {
        let got = search_repositories(f.ctx(), actor, query.clone(), page).await?;
        names.extend(got.items.into_iter().map(|r| r.full_name));
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(limit),
            None => return Ok(names),
        }
    }
}

async fn create_with(f: &Fixture, owner: UserId, name: &str, description: &str, visibility: Visibility) {
    let input = CreateRepository {
        name: name.to_owned(),
        description: Some(description.to_owned()),
        visibility,
        ..Default::default()
    };
    repos::create_repository(f.ctx(), &user(owner, false), input)
        .await
        .unwrap();
}

#[tokio::test]
async fn searches_show_exactly_the_repositories_the_actor_may_read() {
    // Compared with the access decision for every repository, so it stays true when the decision grows:
    // `get_repository` is the decision, the search must agree.
    let f = Fixture::new().await;
    let carol = make_user(&f, "carol").await;
    let dave = make_user(&f, "dave").await;
    let mut all = Vec::new();
    for (owner, who) in [(f.alice, "a"), (f.bob, "b"), (f.admin, "r")] {
        for visibility in [Visibility::Public, Visibility::Internal, Visibility::Private] {
            let name = format!("{who}-{visibility:?}").to_ascii_lowercase();
            all.push(f.create(owner, &name, visibility).await);
        }
    }
    // Collaborators of each role, on private and internal repositories.
    let (a_internal, a_private, b_private) = (all[1].id, all[2].id, all[5].id);
    collaborate(&f, a_private, f.bob, Role::Read).await;
    collaborate(&f, a_private, carol, Role::Write).await;
    collaborate(&f, b_private, carol, Role::Admin).await;
    collaborate(&f, a_internal, dave, Role::Admin).await;
    // A private organization of alice with teams (E05.11): carol reads every repository, dave writes the
    // private one, bob writes its issues only (he does not see it).
    let org = CreateOrganization {
        name: "teamorg".to_owned(),
        visibility: OrgVisibility::Private,
        ..Default::default()
    };
    orgs::create_organization(f.ctx(), &user(f.alice, false), org)
        .await
        .unwrap();
    for visibility in [Visibility::Public, Visibility::Internal, Visibility::Private] {
        let input = CreateRepository {
            owner: Some(UserRef::Name("teamorg".to_owned())),
            name: format!("t-{visibility:?}").to_ascii_lowercase(),
            visibility,
            ..Default::default()
        };
        all.push(
            repos::create_repository(f.ctx(), &user(f.alice, false), input)
                .await
                .unwrap(),
        );
    }
    let t_private = all[11].id;
    let mut readers = CreateTeam::new("teamorg", "readers", Role::Read);
    readers.includes_all_repositories = true;
    let writers = CreateTeam::new("teamorg", "writers", Role::Write);
    let mut triage = CreateTeam::new("teamorg", "triage", Role::Write);
    triage.units = Some(TeamUnits {
        issues: UnitAccess::Write,
        ..TeamUnits::default()
    });
    for (input, member, listed) in [
        (readers, carol, false),
        (writers, dave, true),
        (triage, f.bob, true),
    ] {
        let team = teams::create_team(f.ctx(), &user(f.alice, false), input)
            .await
            .unwrap()
            .id;
        let member = TeamMemberInput {
            team: team.into(),
            user: member.into(),
        };
        teams::add_team_member(f.ctx(), &user(f.alice, false), member)
            .await
            .unwrap();
        if listed {
            let repo = TeamRepositoryInput {
                team: team.into(),
                repo: RepoRef::Id(t_private),
            };
            teams::add_team_repository(f.ctx(), &user(f.alice, false), repo)
                .await
                .unwrap();
        }
    }
    // The teams count: dave and carol read the private repository, bob (issues only) does not.
    for (who, reads) in [(dave, true), (carol, true), (f.bob, false)] {
        let got = repos::get_repository(f.ctx(), &user(who, false), RepoRef::Id(t_private)).await;
        assert_eq!(got.is_ok(), reads, "{who:?}");
    }
    let actors = [
        Actor::Anonymous,
        Actor::System,
        user(f.alice, false),
        user(f.bob, false),
        user(carol, false),
        user(dave, false),
        user(f.admin, true),
        token(carol, false, "read:repository", None, false),
        token(carol, false, "read:repository", Some(&[b_private]), false),
        token(f.alice, false, "read:repository", None, false),
        token(
            f.alice,
            false,
            "read:repository",
            Some(&[all[1].id, all[2].id, all[3].id, all[5].id]),
            false,
        ),
        token(f.admin, true, "write:repository", None, false),
        token(f.alice, false, "write:issue", None, false),
        token(dave, false, "read:repository", None, false),
    ];
    for require_sign_in in [false, true] {
        settings(
            f.ctx(),
            UpdateInstanceSettings {
                require_sign_in: Some(require_sign_in),
                ..Default::default()
            },
        )
        .await;
        for actor in &actors {
            let mut readable = BTreeSet::new();
            for repo in &all {
                if repos::get_repository(f.ctx(), actor, RepoRef::Id(repo.id))
                    .await
                    .is_ok()
                {
                    readable.insert(repo.full_name.clone());
                }
            }
            for limit in [1, 100] {
                let found = all_repos(&f, actor, &RepositorySearch::default(), limit).await;
                let found = found.map(|names| names.into_iter().collect::<BTreeSet<_>>());
                if readable.is_empty() {
                    // Nothing readable: an empty list or a refusal of the whole search.
                    assert!(
                        found.as_ref().map_or(true, BTreeSet::is_empty),
                        "{actor:?} {found:?}"
                    );
                } else {
                    assert_eq!(
                        found,
                        Ok(readable.clone()),
                        "{actor:?}, sign-in {require_sign_in}"
                    );
                }
                // A text that matches everything agrees as well.
                let found = all_repos(&f, actor, &repo_search("-"), limit).await;
                let found = found.map(|names| names.into_iter().collect::<BTreeSet<_>>());
                assert!(
                    found.as_ref().map_or(true, |found| *found == readable),
                    "{actor:?} {found:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn text_matches_name_or_description_without_regard_to_case() {
    let f = Fixture::new().await;
    create_with(&f, f.alice, "Compiler", "A tool", Visibility::Public).await;
    create_with(
        &f,
        f.alice,
        "editor",
        "Fast COMPILER front end",
        Visibility::Public,
    )
    .await;
    create_with(&f, f.alice, "other", "100%_sure", Visibility::Public).await;
    create_with(&f, f.alice, "plain", "nothing", Visibility::Public).await;
    let actor = Actor::Anonymous;
    let found = |text: &'static str| {
        let f = &f;
        let actor = &actor;
        async move { all_repos(f, actor, &repo_search(text), 50).await.unwrap() }
    };
    assert_eq!(found("compil").await, ["alice/Compiler", "alice/editor"]);
    assert_eq!(found("  COMPILER ").await, ["alice/Compiler", "alice/editor"]);
    assert_eq!(found("front").await, ["alice/editor"]);
    // LIKE wildcards in the text are literal.
    assert_eq!(found("%").await, ["alice/other"]);
    assert_eq!(found("_s").await, ["alice/other"]);
    assert_eq!(found("0%_").await, ["alice/other"]);
    assert_eq!(found("\\").await, Vec::<String>::new());
    assert_eq!(found("zzz").await, Vec::<String>::new());
    assert_eq!(found("").await.len(), 4);
    let owner = RepositorySearch {
        owner: Some("ALICE".into()),
        ..Default::default()
    };
    assert_eq!(all_repos(&f, &actor, &owner, 50).await.unwrap().len(), 4);
    let owner = RepositorySearch {
        owner: Some("bob".into()),
        ..Default::default()
    };
    assert!(all_repos(&f, &actor, &owner, 50).await.unwrap().is_empty());

    let long = "x".repeat(TEXT_MAX_LEN + 1);
    let result = search_repositories(f.ctx(), &actor, repo_search(&long), PageRequest::first()).await;
    assert_eq!(result, Err(invalid(&[("text", codes::TOO_LONG)])));
}

#[tokio::test]
async fn sorting_and_cursors_are_stable() {
    let f = Fixture::new().await;
    // Created in this order, with the clock moving between them; "b" is changed last.
    for name in ["delta", "alpha", "Charlie", "bravo", "echo"] {
        f.create(f.alice, name, Visibility::Public).await;
        f.t.clock.advance(Duration::from_secs(10));
    }
    f.t.clock.advance(Duration::from_secs(10));
    let rename = repos::UpdateRepository {
        description: Some("touched".into()),
        ..repos::UpdateRepository::of(
            repos::get_repository(
                f.ctx(),
                &Actor::System,
                RepoRef::Name {
                    owner: "alice".into(),
                    name: "bravo".into(),
                },
            )
            .await
            .unwrap()
            .id,
        )
    };
    repos::update_repository(f.ctx(), &Actor::System, rename)
        .await
        .unwrap();

    let actor = Actor::Anonymous;
    let expected: [(Sort, Option<SortOrder>, [&str; 5]); 6] = [
        (Sort::Name, None, ["alpha", "bravo", "Charlie", "delta", "echo"]),
        (
            Sort::Name,
            Some(SortOrder::Desc),
            ["echo", "delta", "Charlie", "bravo", "alpha"],
        ),
        (
            Sort::Created,
            None,
            ["echo", "bravo", "Charlie", "alpha", "delta"],
        ),
        (
            Sort::Created,
            Some(SortOrder::Asc),
            ["delta", "alpha", "Charlie", "bravo", "echo"],
        ),
        (
            Sort::Updated,
            None,
            ["bravo", "echo", "Charlie", "alpha", "delta"],
        ),
        (
            Sort::Updated,
            Some(SortOrder::Asc),
            ["delta", "alpha", "Charlie", "echo", "bravo"],
        ),
    ];
    for (sort, order, want) in expected {
        let query = RepositorySearch {
            sort,
            order,
            ..Default::default()
        };
        let want: Vec<String> = want.iter().map(|n| format!("alice/{n}")).collect();
        for limit in [1, 2, 5] {
            assert_eq!(
                all_repos(&f, &actor, &query, limit).await.unwrap(),
                want,
                "{sort:?} {order:?} {limit}"
            );
        }
    }

    // Items added while paging do not shift the pages: the cursor is a position, not an offset.
    let query = RepositorySearch::default();
    let first = search_repositories(f.ctx(), &actor, query.clone(), PageRequest::first().with_limit(2))
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    f.create(f.alice, "aaa-new", Visibility::Public).await;
    let second = search_repositories(
        f.ctx(),
        &actor,
        query.clone(),
        PageRequest::after(first.next_cursor.clone().unwrap()).with_limit(2),
    )
    .await
    .unwrap();
    let names: Vec<_> = second.items.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["Charlie", "delta"]);

    // A cursor of another sort, order or list, or a broken one, is refused.
    let cursor = first.next_cursor.unwrap();
    for bad in [
        RepositorySearch {
            sort: Sort::Created,
            ..Default::default()
        },
        RepositorySearch {
            order: Some(SortOrder::Desc),
            ..Default::default()
        },
    ] {
        let result = search_repositories(f.ctx(), &actor, bad, PageRequest::after(cursor.clone())).await;
        assert_eq!(result, Err(invalid(&[("cursor", codes::INVALID)])));
    }
    let result = search_users(f.ctx(), &actor, UserSearch::default(), PageRequest::after(cursor)).await;
    assert_eq!(result, Err(invalid(&[("cursor", codes::INVALID)])));
    let result = search_repositories(
        f.ctx(),
        &actor,
        RepositorySearch::default(),
        PageRequest::after(Cursor::from("garbage".to_owned())),
    )
    .await;
    assert_eq!(result, Err(invalid(&[("cursor", codes::INVALID)])));
}

#[tokio::test]
async fn users_by_name_and_display_name_with_disabled_and_email_for_administrators() {
    let f = Fixture::new().await;
    let make = |name: &'static str, display: &'static str| {
        let f = &f;
        async move {
            let input = CreateUser {
                name: name.to_owned(),
                email: format!("{name}@secret.example"),
                display_name: Some(display.to_owned()),
                ..Default::default()
            };
            users::create_user(f.ctx(), &Actor::System, input).await.unwrap()
        }
    };
    make("carol", "Carol the Great").await;
    let dave = make("dave", "David Greatest").await;
    users::disable_user(f.ctx(), &Actor::System, UserRef::Id(dave.id))
        .await
        .unwrap();
    let names = |actor: Actor, text: &'static str| {
        let f = &f;
        async move {
            let query = UserSearch {
                text: Some(text.to_owned()),
                ..Default::default()
            };
            search_users(f.ctx(), &actor, query, PageRequest::first())
                .await
                .map(|page| page.items.into_iter().map(|u| u.name).collect::<Vec<_>>())
        }
    };
    let bob = user(f.bob, false);
    assert_eq!(names(bob.clone(), "great").await, Ok(vec!["carol".to_owned()]));
    assert_eq!(names(bob.clone(), "CAROL").await, Ok(vec!["carol".to_owned()]));
    assert_eq!(
        names(Actor::Anonymous, "great").await,
        Ok(vec!["carol".to_owned()])
    );
    assert_eq!(names(bob.clone(), "secret.example").await, Ok(vec![]));
    assert_eq!(names(bob, "dave").await, Ok(vec![]));
    for admin in [user(f.admin, true), Actor::System] {
        assert_eq!(
            names(admin.clone(), "great").await,
            Ok(vec!["carol".to_owned(), "dave".to_owned()])
        );
        assert_eq!(
            names(admin, "SECRET.example").await,
            Ok(vec!["carol".to_owned(), "dave".to_owned()])
        );
    }
    // A token needs read:user (or read:admin as an administrator).
    let no_scope = token(f.bob, false, "read:repository", None, false);
    assert_eq!(names(no_scope, "a").await, Err(Error::Forbidden));
    let admin_token = token(f.admin, true, "read:admin", None, false);
    assert_eq!(names(admin_token, "dave").await, Ok(vec!["dave".to_owned()]));
}

#[tokio::test]
async fn instance_setting_hides_discovery_from_anonymous_actors() {
    let f = Fixture::new().await;
    f.create(f.alice, "open", Visibility::Public).await;
    let anonymous = Actor::Anonymous;
    let ask = |actor: Actor| {
        let f = &f;
        async move {
            (
                search_repositories(f.ctx(), &actor, RepositorySearch::default(), PageRequest::first())
                    .await
                    .map(|p| p.items.len()),
                search_users(f.ctx(), &actor, UserSearch::default(), PageRequest::first())
                    .await
                    .map(|p| p.items.len()),
            )
        }
    };
    assert_eq!(ask(anonymous.clone()).await, (Ok(1), Ok(3)));
    settings(
        f.ctx(),
        UpdateInstanceSettings {
            discovery_requires_sign_in: Some(true),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        ask(anonymous.clone()).await,
        (Err(Error::Unauthenticated), Err(Error::Unauthenticated))
    );
    assert_eq!(ask(user(f.bob, false)).await, (Ok(1), Ok(3)));
    // Reading a public repository stays possible: only discovery is hidden.
    assert!(
        repos::get_repository(
            f.ctx(),
            &anonymous,
            RepoRef::Name {
                owner: "alice".into(),
                name: "open".into()
            }
        )
        .await
        .is_ok()
    );
    assert!(
        instance::get_instance_settings(f.ctx(), &Actor::System)
            .await
            .unwrap()
            .discovery_requires_sign_in
    );
    settings(
        f.ctx(),
        UpdateInstanceSettings {
            discovery_requires_sign_in: Some(false),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(ask(anonymous).await, (Ok(1), Ok(3)));
}

const REPOS_IN_BUDGET_TEST: i64 = 10_000;

/// 10,000 repositories inserted through the store in one transaction (no bare repositories on disk: the
/// searches only read rows).
async fn insert_many(t: &TestCtx) -> Vec<UserId> {
    let mut tx = t.store.write().await.unwrap();
    let now = super::T0;
    let mut owners = Vec::new();
    for n in 0..20 {
        let name = format!("owner{n:02}");
        let email = format!("{name}@example.com");
        let id = user_store::insert(
            &mut tx,
            &NewUser {
                name: &name,
                lower_name: &name,
                email: &email,
                lower_email: &email,
                display_name: &format!("Owner Number {n}"),
                is_admin: n == 0,
                state: "active",
                password_hash: None,
                now,
            },
        )
        .await
        .unwrap();
        owners.push(id);
    }
    for n in 0..REPOS_IN_BUDGET_TEST {
        let name = format!("project-{n:05}");
        let description = if n % 97 == 0 {
            "has a needle inside"
        } else {
            "ordinary"
        };
        let at = now.checked_add(Duration::from_secs(n as u64)).unwrap();
        let id = repo_store::insert(
            &mut tx,
            &NewRepo {
                owner_id: owners[(n % 20) as usize],
                name: &name,
                lower_name: &name,
                description,
                visibility: visibility_of(n),
                default_branch: "main",
                object_format: "sha1",
                now: at,
            },
        )
        .await
        .unwrap();
        if collaborates(n) {
            let role = ["read", "write", "admin"][(n % 9 / 3) as usize];
            cove_store::collaborators::insert(&mut tx, id, owners[5], role, at)
                .await
                .unwrap();
        }
    }
    tx.commit().await.unwrap();
    owners
}

/// A third private, a sixth internal, the rest public.
fn visibility_of(n: i64) -> &'static str {
    match n % 6 {
        0 | 3 => "private",
        4 => "internal",
        _ => "public",
    }
}

/// Whether the member (`owners[5]`) collaborates on the repository `n` (private ones of others only).
fn collaborates(n: i64) -> bool {
    n % 3 == 0 && n % 40 == 3
}

#[tokio::test]
async fn ten_thousand_repositories_cost_one_query_per_search() {
    let t = TestCtx::new().await;
    let owners = insert_many(&t).await;
    let member = user(owners[5], false);
    let admin = user(owners[0], true);
    let bound = Duration::from_secs(10);

    for actor in [Actor::Anonymous, member, admin] {
        for sort in [Sort::Name, Sort::Updated, Sort::Created] {
            for order in [SortOrder::Asc, SortOrder::Desc] {
                for text in [None, Some("needle"), Some("project-0999")] {
                    let query = RepositorySearch {
                        text: text.map(str::to_owned),
                        sort,
                        order: Some(order),
                        ..Default::default()
                    };
                    // The first page, then a page deep inside the table.
                    let started = Instant::now();
                    let (first, queries) = count_queries(search_repositories(
                        &t.ctx,
                        &actor,
                        query.clone(),
                        PageRequest::first().with_limit(100),
                    ))
                    .await;
                    let first = first.unwrap();
                    assert_eq!(queries, 1, "{actor:?} {sort:?} {order:?} {text:?}");
                    assert!(first.items.len() <= 100);
                    assert!(started.elapsed() < bound);
                    let mut page = first;
                    for _ in 0..3 {
                        let Some(cursor) = page.next_cursor.clone() else {
                            break;
                        };
                        let (next, queries) = count_queries(search_repositories(
                            &t.ctx,
                            &actor,
                            query.clone(),
                            PageRequest::after(cursor).with_limit(100),
                        ))
                        .await;
                        assert_eq!(queries, 1, "{actor:?} {sort:?} {order:?} {text:?}");
                        page = next.unwrap();
                    }
                }
            }
        }
    }

    // The counts are right, not only cheap: the anonymous actor sees the public half, the administrator
    // everything, and a member the internal ones, their own private ones and those they collaborate on as
    // well.
    let count = |actor: Actor, text: Option<&'static str>| {
        let t = &t;
        async move {
            let mut total = 0;
            let mut page = PageRequest::first().with_limit(100);
            loop {
                let query = RepositorySearch {
                    text: text.map(str::to_owned),
                    ..Default::default()
                };
                let got = search_repositories(&t.ctx, &actor, query, page).await.unwrap();
                total += got.items.len();
                match got.next_cursor {
                    Some(cursor) => page = PageRequest::after(cursor).with_limit(100),
                    None => return total,
                }
            }
        }
    };
    let of = |visibility: &str| {
        (0..REPOS_IN_BUDGET_TEST)
            .filter(|n| visibility_of(*n) == visibility)
            .count()
    };
    let all = REPOS_IN_BUDGET_TEST as usize;
    assert_eq!(count(Actor::Anonymous, None).await, of("public"));
    assert_eq!(count(user(owners[0], true), None).await, all);
    let own_private = (0..REPOS_IN_BUDGET_TEST)
        .filter(|n| visibility_of(*n) == "private" && n % 20 == 5)
        .count();
    let shared = (0..REPOS_IN_BUDGET_TEST).filter(|n| collaborates(*n)).count();
    assert!(shared > 0);
    assert_eq!(
        count(user(owners[5], false), None).await,
        of("public") + of("internal") + own_private + shared
    );
    let needles = (0..REPOS_IN_BUDGET_TEST).filter(|n| n % 97 == 0).count();
    assert_eq!(count(user(owners[0], true), Some("needle")).await, needles);

    // Users: one query as well.
    let (found, queries) = count_queries(search_users(
        &t.ctx,
        &admin_of(&owners),
        UserSearch {
            text: Some("number 1".into()),
            ..Default::default()
        },
        PageRequest::first(),
    ))
    .await;
    assert_eq!(queries, 1);
    assert_eq!(found.unwrap().items.len(), 11);
}

fn admin_of(owners: &[UserId]) -> Actor {
    user(owners[0], true)
}
